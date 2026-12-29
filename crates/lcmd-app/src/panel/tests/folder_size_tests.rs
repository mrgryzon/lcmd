//! GUI test of the folder sizes started by Space. Ignored: it must run in its
//! own process on an isolated X11 display; keys are real XTEST events.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{
    AppState, CancelToken, ConfigStore, Entry, Location, Msg, ReadSeek, Side, Vfs, VfsCaps,
    VfsError, WriteOpts, format_size_iec,
};
use libadwaita::{self as adw, prelude::*};

use crate::panel::entry_object::EntryObject;
use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

/// The local VFS with a delay per listing, standing in for a slow remote.
struct SlowVfs;

impl Vfs for SlowVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        for _ in 0..6 {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        lcmd_core::LocalVfs.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        lcmd_core::LocalVfs.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        lcmd_core::LocalVfs.open_read(location)
    }
    fn open_write(
        &self,
        _: &Location,
        _: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn create_dir(&self, _: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn remove(&self, _: &Location, _: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn rename(&self, _: &Location, _: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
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
        let work = directory.join("work");
        std::fs::create_dir_all(directory.join("config")).unwrap();
        // alpha: 1234 bytes (1000 + 200 + 34 in a subfolder); beta: 2000;
        // gamma: empty; slow: a deep chain with 10 bytes per level.
        std::fs::create_dir_all(work.join("alpha/sub")).unwrap();
        std::fs::write(work.join("alpha/a.bin"), vec![0; 1000]).unwrap();
        std::fs::write(work.join("alpha/b.bin"), vec![0; 200]).unwrap();
        std::fs::write(work.join("alpha/sub/c.bin"), vec![0; 34]).unwrap();
        std::fs::create_dir_all(work.join("beta")).unwrap();
        std::fs::write(work.join("beta/big.bin"), vec![0; 2000]).unwrap();
        std::fs::create_dir_all(work.join("gamma")).unwrap();
        let mut deep = work.join("slow");
        for level in 0..80 {
            std::fs::create_dir_all(&deep).unwrap();
            std::fs::write(deep.join("f"), vec![0; 10]).unwrap();
            deep = deep.join(format!("l{level}"));
        }
        std::fs::write(work.join("top.txt"), "12345").unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window
            .registry()
            .register(Location::local(work.join("slow")), Arc::new(SlowVfs));
        window.set_default_size(1100, 700);
        window.present();
        let harness = Self {
            window,
            _app: app,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.window.dispatch(Msg::SetViewMode("full".into()));
        harness.press(&[]);
        harness
            .window
            .panel(harness.window.active())
            .view()
            .grab_focus();
        Self::pump(Duration::from_millis(300));
        harness
    }

    fn work(&self) -> std::path::PathBuf {
        self.directory.join("work")
    }

    fn panel(&self) -> &crate::panel::PanelView {
        self.window.panel(Side::Left)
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(150));
    }

    fn select(&self, name: &str) {
        assert!(
            self.panel()
                .select_location(&Location::local(self.work().join(name))),
            "{name} is listed"
        );
        Self::pump(Duration::from_millis(100));
    }

    /// The Size column text of the row `name`.
    fn size_of(&self, name: &str) -> Option<String> {
        let selection = self.panel().selection();
        (0..selection.n_items())
            .filter_map(|index| selection.item(index).and_downcast::<EntryObject>())
            .find(|object| object.name() == name)
            .map(|object| object.size())
    }

    fn marked(&self) -> Vec<String> {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        let mut names: Vec<_> = tab
            .listing
            .entries
            .iter()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn status(&self) -> String {
        self.panel().status_text().to_string()
    }

    fn idle(&self) -> bool {
        self.panel().folder_size_activity() == (0, 0)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn space_marks_and_sizes_folders_until_the_directory_changes() {
    let h = Harness::new("folder-sizes");
    let text = |bytes: u64| format_size_iec(bytes);
    assert_eq!(h.size_of("alpha").as_deref(), Some(""), "no size yet");

    // Space on a folder marks it as before, moves down, and shows its size.
    h.select("alpha");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["alpha"]);
    assert_eq!(
        h.panel().selected_entry().unwrap().name.to_string_lossy(),
        "beta",
        "the cursor moves down as before"
    );
    h.wait("alpha size", &|| {
        h.size_of("alpha").as_deref() == Some(text(1234).as_str())
    });

    // Several folders in quick succession, then a file (marked, not sized).
    h.press(&["space", "space", "space", "space"]);
    assert_eq!(
        h.marked(),
        ["alpha", "beta", "gamma", "slow", "top.txt"],
        "every Space marks"
    );
    // The sizes are computed one after the other, so how soon the slow folder
    // is reached depends on how fast the others finish (slower on Windows):
    // wait for its running total, which stays up for seconds.
    h.wait("the running total of the slow folder", &|| {
        h.size_of("slow").is_some_and(|size| size.ends_with('…'))
    });
    assert_eq!(
        h.size_of("top.txt").as_deref(),
        Some("5 B"),
        "files unchanged"
    );
    screenshot("folder-sizes-computing");
    h.wait("all sizes", &|| {
        h.size_of("slow").as_deref() == Some(text(800).as_str())
    });
    assert_eq!(h.size_of("beta").as_deref(), Some(text(2000).as_str()));
    assert_eq!(h.size_of("gamma").as_deref(), Some(text(0).as_str()));
    let total = 1234 + 2000 + 800 + 5;
    h.wait("marked total in the status bar", &|| {
        h.status()
            .contains(&format!("5 of 5 items · {}", text(total)))
    });
    screenshot("folder-sizes-done");

    // Unmarking keeps the known size and does not recompute.
    h.select("alpha");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["beta", "gamma", "slow", "top.txt"]);
    assert_eq!(h.size_of("alpha").as_deref(), Some(text(1234).as_str()));
    h.wait("status without alpha", &|| {
        h.status()
            .contains(&format!("4 of 5 items · {}", text(total - 1234)))
    });
    assert_eq!(h.panel().folder_size_count(), 4);

    // Changing directory clears the sizes.
    h.select("alpha");
    h.press(&["Return"]);
    h.wait("in alpha", &|| {
        h.window.location(Side::Left) == Location::local(h.work().join("alpha"))
    });
    h.press(&["BackSpace"]);
    h.wait("back in work", &|| {
        h.window.location(Side::Left) == Location::local(h.work()) && h.size_of("alpha").is_some()
    });
    assert_eq!(h.size_of("alpha").as_deref(), Some(""));
    assert_eq!(h.size_of("beta").as_deref(), Some(""));
    assert_eq!(h.panel().folder_size_count(), 0);
    assert!(h.idle());

    // Leaving a directory cancels a measurement that is still running.
    h.select("slow");
    h.press(&["space"]);
    assert_eq!(h.panel().folder_size_activity().0, 1, "slow is running");
    let started = Instant::now();
    h.select("alpha");
    h.press(&["Return"]);
    h.wait("no background work left", &|| h.idle());
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "cancelled promptly, not run to the end: {:?}",
        started.elapsed()
    );
    assert_eq!(h.panel().folder_size_count(), 0);
    h.press(&["BackSpace"]);
    h.wait("back in work again", &|| {
        h.window.location(Side::Left) == Location::local(h.work()) && h.size_of("slow").is_some()
    });
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        h.size_of("slow").as_deref(),
        Some(""),
        "a cancelled size never shows up"
    );
    assert!(h.idle());

    // "Calculate folder sizes": the marked folders only, else every folder.
    for name in ["beta", "slow"] {
        let entry = h
            .panel()
            .entries()
            .into_iter()
            .find(|entry| entry.name == name)
            .unwrap();
        h.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
    }
    assert_eq!(h.marked(), ["beta", "slow"]);
    gio::prelude::ActionGroupExt::activate_action(&h.window, "calc-folder-sizes", None);
    h.wait("marked folders sized", &|| {
        h.size_of("slow").as_deref() == Some(text(800).as_str())
    });
    assert_eq!(h.size_of("beta").as_deref(), Some(text(2000).as_str()));
    assert_eq!(
        h.size_of("gamma").as_deref(),
        Some(""),
        "unmarked folder skipped"
    );
    assert_eq!(
        h.size_of("alpha").as_deref(),
        Some(""),
        "unmarked folder skipped"
    );
    h.window.dispatch(Msg::ClearMarks);
    gio::prelude::ActionGroupExt::activate_action(&h.window, "calc-folder-sizes", None);
    h.wait("all folders sized", &|| {
        h.size_of("alpha").as_deref() == Some(text(1234).as_str())
    });
    assert_eq!(h.panel().folder_size_count(), 4);
    h.wait("idle again", &|| h.idle());
}

fn collect_widgets(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect_widgets(&next, out);
    }
}

impl Harness {
    /// Opens Preferences > Panels, applies `change` to its rows, shoots the
    /// group as `shot` (when given) and closes the dialog again.
    fn preferences(&self, shot: Option<&str>, change: &dyn Fn(&adw::SwitchRow, &adw::ComboRow)) {
        let (close, root) = crate::settings::test_open_panels(&self.window);
        Self::pump(Duration::from_millis(600));
        let mut all = Vec::new();
        collect_widgets(&root, &mut all);
        let switch = all
            .iter()
            .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
            .find(|row| row.title() == "Space moves to the next item")
            .expect("switch row")
            .clone();
        let combo = all
            .iter()
            .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
            .find(|row| row.title() == "Space key")
            .expect("combo row")
            .clone();
        change(&switch, &combo);
        Self::pump(Duration::from_millis(300));
        if let Some(shot) = shot {
            screenshot(shot);
        }
        close();
        Self::pump(Duration::from_millis(300));
        self.panel().view().grab_focus();
        Self::pump(Duration::from_millis(200));
    }

    fn cursor(&self) -> String {
        self.panel()
            .selected_entry()
            .unwrap()
            .name
            .to_string_lossy()
            .into_owned()
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn space_options_move_cursor_and_size_only() {
    let h = Harness::new("space-options");
    let text = |bytes: u64| format_size_iec(bytes);

    // Default: marks, sizes and advances.
    h.select("alpha");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["alpha"]);
    assert_eq!(h.cursor(), "beta");
    h.wait("alpha size", &|| {
        h.size_of("alpha").as_deref() == Some(text(1234).as_str())
    });
    h.window.dispatch(Msg::ClearMarks);

    // Switch off through the real Preferences row.
    h.preferences(Some("space-option-rows"), &|switch, combo| {
        assert!(switch.is_active(), "on by default");
        assert_eq!(combo.selected(), 0, "mark and size by default");
        switch.set_active(false);
    });
    assert!(!h.window.config_snapshot().general.space_moves_cursor);

    // Full view: the cursor stays, the mark toggles, folder size still starts.
    h.select("beta");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["beta"]);
    assert_eq!(h.cursor(), "beta", "cursor stays");
    h.wait("beta size", &|| {
        h.size_of("beta").as_deref() == Some(text(2000).as_str())
    });
    h.wait("status total", &|| {
        h.status()
            .contains(&format!("1 of 5 items · {}", text(2000)))
    });
    h.press(&["space"]);
    assert_eq!(h.marked(), Vec::<String>::new());
    assert_eq!(h.cursor(), "beta");
    assert_eq!(h.size_of("beta").as_deref(), Some(text(2000).as_str()));

    // The last item stays put too, and Insert still advances.
    h.select("top.txt");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["top.txt"]);
    assert_eq!(h.cursor(), "top.txt");
    h.press(&["space"]);
    h.select("gamma");
    h.press(&["Insert"]);
    assert_eq!(h.marked(), ["gamma"]);
    assert_eq!(h.cursor(), "slow", "Insert always moves down");
    h.press(&["Insert"]);
    h.window.dispatch(Msg::ClearMarks);

    // Brief view.
    h.window.dispatch(Msg::SetViewMode("brief".into()));
    Harness::pump(Duration::from_millis(400));
    h.panel().view().grab_focus();
    h.select("alpha");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["alpha"]);
    assert_eq!(h.cursor(), "alpha", "brief: cursor stays");
    h.press(&["space"]);
    assert_eq!(h.marked(), Vec::<String>::new());
    h.window.dispatch(Msg::SetViewMode("full".into()));
    Harness::pump(Duration::from_millis(400));
    h.panel().view().grab_focus();

    // Size only, cursor still staying.
    h.preferences(Some("space-option-size-only"), &|_, combo| {
        combo.set_selected(1);
    });
    assert_eq!(
        h.window.config_snapshot().general.space_action,
        lcmd_core::SpaceAction::SizeOnly
    );
    h.select("gamma");
    h.press(&["space"]);
    assert_eq!(h.marked(), Vec::<String>::new(), "size only never marks");
    assert_eq!(h.cursor(), "gamma");
    h.wait("gamma size", &|| {
        h.size_of("gamma").as_deref() == Some(text(0).as_str())
    });
    assert!(h.status().contains("0 of 5 items"), "{}", h.status());
    // A known size is not restarted; files do nothing.
    h.press(&["space"]);
    assert!(h.idle());
    h.select("top.txt");
    h.press(&["space"]);
    assert_eq!(h.marked(), Vec::<String>::new());
    assert_eq!(h.cursor(), "top.txt");

    // Size only and moving on: advances, never marks; Insert still marks.
    h.preferences(None, &|switch, _| switch.set_active(true));
    h.select("alpha");
    h.press(&["space"]);
    assert_eq!(h.marked(), Vec::<String>::new());
    assert_eq!(h.cursor(), "beta", "moves on in size-only mode");
    h.wait("alpha sized", &|| {
        h.size_of("alpha").as_deref() == Some(text(1234).as_str())
    });
    h.select("slow");
    h.press(&["Insert"]);
    assert_eq!(h.marked(), ["slow"], "Insert still marks");
    h.wait("status shows the mark", &|| {
        h.status().contains("1 of 5 items")
    });

    // Back to mark and size.
    h.preferences(None, &|_, combo| combo.set_selected(0));
    assert_eq!(
        h.window.config_snapshot().general.space_action,
        lcmd_core::SpaceAction::MarkAndSize
    );
    h.select("beta");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["beta", "slow"]);
    assert_eq!(h.cursor(), "gamma");
    assert!(h.idle() || h.panel().folder_size_activity().0 == 0);
}

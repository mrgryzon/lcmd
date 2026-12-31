//! GUI tests of the disk usage tool. Ignored: each must run in its own process on an
//! isolated X11 display (`tools/test-in-container.sh --ignored --filter disk_usage`).
#![allow(clippy::unused_self)]

#[path = "../../../../lcmd-formats/tests/support/fat_builder.rs"]
#[allow(clippy::duplicate_mod, dead_code)]
mod fat_builder;
#[path = "../../../../lcmd-formats/tests/support/vdisk_builder.rs"]
#[allow(clippy::duplicate_mod, dead_code)]
mod vdisk_builder;

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::disk_usage::{LinkPolicy, MountPolicy, SizeMeasure, UsageMode, UsageOptions};
use lcmd_core::{AppState, ConfigStore, Entry, Location, Side, format_size_iec};
use libadwaita::prelude::*;

use crate::panel::EntryObject;
use crate::tests::slow_vfs::SlowVfs;
use crate::tools::usage_view;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

fn write(path: &Path, bytes: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![b'x'; bytes]).unwrap();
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
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("work").join("left");
        let right = root.join("work").join("right");
        // Apparent sizes, biggest first: big 400000, medium 200000, file.bin 150000,
        // small 50000, tiny 10000, tinier.txt 5000.
        write(&left.join("big/big1"), 300_000);
        write(&left.join("big/big2"), 100_000);
        write(&left.join("medium/m"), 200_000);
        write(&left.join("small/s"), 50_000);
        write(&left.join("tiny/t"), 10_000);
        write(&left.join("tinier.txt"), 5_000);
        write(&left.join("file.bin"), 150_000);
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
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
        window.set_default_size(1200, 800);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listings", &|| {
            harness.window.panel(Side::Left).entries().len() >= 6
        });
        harness
    }

    fn left(&self) -> PathBuf {
        self.root.join("work").join("left")
    }

    fn right(&self) -> PathBuf {
        self.root.join("work").join("right")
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
        self.wait_for(what, condition);
    }

    fn wait_for(&self, what: &str, condition: &dyn Fn() -> bool) {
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
        Self::pump(Duration::from_millis(300));
    }

    fn action(&self, name: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, name, None);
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

    /// A visible widget of the open dialog or of the usage bar by widget name.
    fn widget<T: IsA<gtk::Widget>>(&self, name: &str) -> T {
        self.find(name)
            .unwrap_or_else(|| panic!("no widget {name}"))
            .downcast::<T>()
            .unwrap_or_else(|_| panic!("widget {name} has another type"))
    }

    fn location(&self) -> Location {
        self.window.location(Side::Left)
    }

    fn rows(&self) -> Vec<EntryObject> {
        let model = self.window.panel(Side::Left).selection();
        (0..model.n_items())
            .filter_map(|index| model.item(index).and_downcast::<EntryObject>())
            .filter(|object| object.entry().is_some())
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.rows().iter().map(EntryObject::column_name).collect()
    }

    fn select(&self, name: &str) {
        // A refresh (after a job, a rescan) empties the list until the reload delivers
        // the rows again, so wait for the row instead of assuming it is there.
        self.wait(&format!("the row {name}"), &|| {
            self.names().iter().any(|row| row == name)
                || self
                    .rows()
                    .iter()
                    .any(|row| row.entry().is_some_and(|entry| entry.name == name))
        });
        let selection = self.window.panel(Side::Left).selection();
        let position = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<EntryObject>()
                    .is_some_and(|object| {
                        object.column_name() == name
                            || object.entry().is_some_and(|entry| entry.name == name)
                    })
            })
            .unwrap_or_else(|| panic!("no row {name}: {:?}", self.names()));
        selection.set_selected(position);
        Self::pump(Duration::from_millis(100));
    }

    fn select_last(&self) {
        let selection = self.window.panel(Side::Left).selection();
        selection.set_selected(selection.n_items() - 1);
        Self::pump(Duration::from_millis(100));
    }

    fn options(&self, root: &Path) -> UsageOptions {
        UsageOptions {
            top: 3,
            measure: SizeMeasure::Apparent,
            ..UsageOptions::new(Location::local(root))
        }
    }

    /// Scans `root` with the apparent size and top 3, and waits for the usage panel.
    fn open_usage(&self, options: UsageOptions) {
        usage_view::start_usage(&self.window, Side::Left, options);
        self.wait("the usage panel", &|| {
            usage_view::is_usage(&self.location())
                && !self.rows().is_empty()
                && !usage_view::scanning(&self.window, Side::Left)
        });
    }

    fn info_text(&self) -> String {
        usage_view::info(&self.location()).expect("usage info").text
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Harness {
    /// A tree whose scan takes a while (every directory read is slow).
    fn slow_root(&self) -> PathBuf {
        let slow = self.root.join("slow");
        for index in 0..40 {
            write(&slow.join(format!("d{index}/f")), 10);
        }
        self.window.registry().register(
            Location::local(&slow),
            Arc::new(SlowVfs(lcmd_core::LocalVfs, Duration::from_millis(150))),
        );
        slow
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_dialog_has_the_documented_defaults_and_starts_a_scan() {
    let h = Harness::new("diskusagedialog");
    h.select("file.bin");
    h.action("disk-usage");
    h.wait("the dialog", &|| h.find("usage-dialog-start").is_some());
    crate::places::gui_tests::places_tests::screenshot("disk-usage-dialog");
    // The cursor is on a file: the folder of the panel.
    let folder: libadwaita::EntryRow = h.widget("usage-dialog-folder");
    assert_eq!(folder.text(), h.left().display().to_string());
    let top: libadwaita::SpinRow = h.widget("usage-dialog-top");
    assert!((top.value() - 20.0).abs() < f64::EPSILON);
    let selected = |name: &str| h.widget::<libadwaita::ComboRow>(name).selected();
    assert_eq!(selected("usage-dialog-mode"), 0, "direct children");
    assert_eq!(selected("usage-dialog-links"), 0, "do not follow");
    assert_eq!(
        selected("usage-dialog-mounts"),
        0,
        "stay on the file system"
    );
    assert_eq!(
        selected("usage-dialog-measure"),
        0,
        "file size is the default"
    );
    // Escape cancels.
    h.widget::<gtk::Button>("usage-dialog-cancel").grab_focus();
    Harness::pump(Duration::from_millis(300));
    h.press(&["Escape"]);
    h.wait("the dialog to close", &|| {
        h.find("usage-dialog-start").is_none()
    });
    assert!(!usage_view::is_usage(&h.location()));

    // With the cursor on a folder, that folder is the default.
    h.select("big");
    h.action("disk-usage");
    h.wait("the dialog", &|| h.find("usage-dialog-start").is_some());
    let folder: libadwaita::EntryRow = h.widget("usage-dialog-folder");
    assert_eq!(folder.text(), h.left().join("big").display().to_string());
    folder.set_text(&h.left().display().to_string());
    h.widget::<libadwaita::SpinRow>("usage-dialog-top")
        .set_value(5.0);
    h.widget::<libadwaita::ComboRow>("usage-dialog-mode")
        .set_selected(1);
    // Enter starts.
    folder.grab_focus();
    Harness::pump(Duration::from_millis(300));
    h.press(&["Return"]);
    h.wait("the usage panel", &|| {
        usage_view::is_usage(&h.location()) && !h.rows().is_empty()
    });
    h.wait("the dialog to close", &|| {
        h.find("usage-dialog-start").is_none()
    });
    // The options are remembered, the folder is not.
    let config = h.window.config_snapshot().disk_usage;
    assert_eq!(config.top(), 5);
    assert_eq!(config.mode, UsageMode::AnyLevel);
    assert_eq!(config.measure, SizeMeasure::Apparent);
    assert_eq!(config.links, LinkPolicy::DontFollow);
    assert_eq!(config.mounts, MountPolicy::StayOnFileSystem);
    let reopened = h
        .window
        .config_snapshot()
        .disk_usage
        .options(h.window.location(Side::Right));
    assert_eq!(reopened.top, 5);
    // Any level: files and folders, with their path below the folder.
    let names = h.names();
    assert_eq!(names.len(), 6, "{names:?}");
    for name in ["big", "big/big1", "medium", "medium/m", "file.bin"] {
        assert!(names.iter().any(|row| row == name), "{name} in {names:?}");
    }
    assert_eq!(names[5], "Others (6 items)");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_shows_progress_and_cancels_with_the_button_and_escape() {
    let h = Harness::new("diskusagecancel");
    let slow = h.slow_root();
    let start = || usage_view::start_usage(&h.window, Side::Left, h.options(&slow));
    start();
    h.wait("the scan to run", &|| {
        usage_view::scanning(&h.window, Side::Left)
    });
    // Progress: items, bytes and the folder, in the panel; the list stays usable.
    let summary: gtk::Label = h.widget("usage-summary");
    h.wait("progress text", &|| summary.text().contains("counted"));
    crate::places::gui_tests::places_tests::screenshot("disk-usage-progress");
    assert!(summary.text().contains("items"), "{}", summary.text());
    assert!(h.widget::<gtk::Button>("usage-cancel").is_visible());
    assert!(!usage_view::is_usage(&h.location()), "still in the folder");
    h.widget::<gtk::Button>("usage-cancel").emit_clicked();
    h.wait("the scan to stop", &|| {
        !usage_view::scanning(&h.window, Side::Left)
    });
    Harness::pump(Duration::from_millis(500));
    assert!(
        !usage_view::is_usage(&h.location()),
        "a cancelled scan shows nothing"
    );
    assert!(!h.widget::<gtk::Button>("usage-cancel").is_visible());
    assert!(!h.widget::<gtk::Box>("usage-bar").is_visible());
    assert!(usage_view::cache().is_empty());

    // Esc in the panel cancels too.
    start();
    h.wait("the scan to run", &|| {
        usage_view::scanning(&h.window, Side::Left)
    });
    h.window.panel(Side::Left).focus_list();
    h.press(&["Escape"]);
    h.wait("the scan to stop", &|| {
        !usage_view::scanning(&h.window, Side::Left)
    });
    Harness::pump(Duration::from_millis(500));
    assert!(!usage_view::is_usage(&h.location()));

    // Left alone, the scan finishes and opens the result.
    start();
    h.wait_for("the usage panel", &|| {
        usage_view::is_usage(&h.location()) && !h.rows().is_empty()
    });
    assert_eq!(usage_view::cache().len(), 1);
    assert!(!h.widget::<gtk::Button>("usage-cancel").is_visible());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_lists_the_biggest_items_others_and_share_bars() {
    let h = Harness::new("diskusagerows");
    h.open_usage(h.options(&h.left()));
    assert_eq!(h.names(), ["big", "medium", "file.bin", "Others (3 items)"]);
    crate::places::gui_tests::places_tests::screenshot("disk-usage-panel");
    let rows = h.rows();
    // Shares of the listed total (815000): 49.1 %, 24.5 %, 18.4 %, 8.0 %.
    let bars: Vec<_> = rows.iter().map(EntryObject::usage_percent).collect();
    assert_eq!(bars, [Some(49), Some(25), Some(18), Some(8)]);
    assert_eq!(rows[0].size(), format_size_iec(400_000));
    assert_eq!(rows[2].size(), format_size_iec(150_000));
    assert_eq!(rows[3].size(), format_size_iec(65_000));
    assert!(rows[3].entry().unwrap().is_dir());
    // The bar classes exist in the cells that are on screen.
    h.wait("rendered rows", &|| {
        h.window.panel(Side::Left).view().first_child().is_some()
    });
    let summary = h.info_text();
    assert!(
        summary.contains(&h.left().display().to_string()),
        "{summary}"
    );
    assert!(summary.contains(&format_size_iec(815_000)), "{summary}");
    assert!(summary.contains("6 items"), "{summary}");
    // The tab and the path bar name the real folder.
    assert_eq!(
        usage_view::title(&h.location()).as_deref(),
        Some("Usage: left")
    );
    // Nor does the tooltip show the internal address.
    let page = h.window.panel(Side::Left).tab_pages()[0].1.clone();
    assert_eq!(page.tooltip().as_deref(), Some("Usage: left"));
    assert_eq!(
        usage_view::real_root(&h.location()),
        Some(Location::local(h.left()))
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_drills_down_opens_others_and_goes_back() {
    let h = Harness::new("diskusagedrill");
    h.open_usage(h.options(&h.left()));
    let root = h.location();

    // Enter on a folder: its own usage; ".." and Backspace go up.
    h.select("big");
    h.window.activate_selected();
    h.wait("big's usage", &|| h.names() == ["big1", "big2"]);
    let big = h.location();
    assert_ne!(big, root);
    assert_eq!(
        h.rows()[0].entry().unwrap().location,
        Location::local(h.left().join("big/big1"))
    );
    h.action("parent");
    h.wait("the parent usage", &|| h.location() == root);
    h.wait("its rows", &|| h.names().len() == 4);

    // Enter on Others opens the next page; ".." goes back to the first one.
    h.select_last();
    assert!(h.rows().last().unwrap().column_name().starts_with("Others"));
    h.window.activate_selected();
    h.wait("the next page", &|| {
        h.location() != root && h.names() == ["small", "tiny", "tinier.txt"]
    });
    h.action("parent");
    h.wait("the first page", &|| {
        h.location() == root && h.names().len() == 4
    });

    // At the scanned root, Backspace leaves for the real parent of the folder ...
    h.action("parent");
    h.wait("the real parent", &|| {
        h.location() == Location::local(h.root.join("work"))
    });
    // ... and Back returns to the result without a scan.
    h.action("history-back");
    h.wait("the result again", &|| h.location() == root);
    assert!(!usage_view::scanning(&h.window, Side::Left));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_arrow_keys_drill_down_and_go_up_like_enter_and_dotdot() {
    let h = Harness::new("diskusagearrows");
    // In a normal folder Right never opens a file (nor an archive) and keeps the location.
    let normal = h.location();
    h.window.panel(Side::Left).focus_list();
    h.select("file.bin");
    h.press(&["Right"]);
    assert_eq!(h.location(), normal);
    h.open_usage(h.options(&h.left()));
    let root = h.location();
    let panel = h.window.panel(Side::Left);
    panel.focus_list();

    // Right on a folder row: its own usage, like Enter.
    h.select("big");
    h.press(&["Right"]);
    h.wait("big's usage", &|| h.names() == ["big1", "big2"]);
    assert!(usage_view::is_usage(&h.location()));
    assert_ne!(h.location(), root);

    // Right on a file row does nothing.
    let big = h.location();
    h.select("big1");
    h.press(&["Right"]);
    assert_eq!(h.location(), big);
    assert!(usage_view::is_usage(&h.location()));

    // Left: back to the parent usage view, the cursor on the folder we came from.
    h.press(&["Left"]);
    h.wait("the parent usage", &|| h.location() == root);
    h.wait("its rows", &|| h.names().len() == 4);
    h.wait("the cursor on big", &|| {
        panel
            .selected_entry()
            .is_some_and(|entry| entry.name == "big")
    });

    // The cursor follows a folder that is not the first row, too.
    h.select("medium");
    h.press(&["Right"]);
    h.wait("medium's usage", &|| h.names() == ["m"]);
    h.press(&["Left"]);
    h.wait("the cursor on medium", &|| {
        h.location() == root
            && panel
                .selected_entry()
                .is_some_and(|entry| entry.name == "medium")
    });

    // Right on Others opens the next page, Left goes back.
    h.select_last();
    assert!(h.rows().last().unwrap().column_name().starts_with("Others"));
    h.press(&["Right"]);
    h.wait("the next page", &|| {
        h.names() == ["small", "tiny", "tinier.txt"]
    });
    h.press(&["Left"]);
    h.wait("the first page", &|| {
        h.location() == root && h.names().len() == 4
    });

    // Left at the scanned root does what Backspace and ".." do there.
    h.press(&["Left"]);
    h.wait("the real parent", &|| {
        h.location() == Location::local(h.root.join("work"))
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_quick_filter_enter_drills_down() {
    let h = Harness::new("diskusagefilterenter");
    h.open_usage(h.options(&h.left()));
    h.window.panel(Side::Left).focus_list();
    h.window.open_quick_filter();
    h.press(&["b", "i", "g"]);
    h.wait("the filtered row", &|| {
        h.window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| entry.name == "big")
    });
    h.press(&["Return"]);
    h.wait("big's usage", &|| h.names() == ["big1", "big2"]);
    assert!(usage_view::is_usage(&h.location()));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_bar_shows_the_view_and_remembers_what_the_user_chose() {
    let h = Harness::new("diskusagebarremember");
    // The saved setting is 20 items; the view on screen shows 6.
    assert_eq!(h.window.config_snapshot().disk_usage.top(), 20);
    h.open_usage(UsageOptions {
        top: 6,
        ..h.options(&h.left())
    });
    assert_eq!(h.widget::<gtk::SpinButton>("usage-top").value_as_int(), 6);
    // Changing the bar changes the view (no rescan) and the remembered options.
    h.widget::<gtk::SpinButton>("usage-top").set_value(7.0);
    h.wait("the view with seven items", &|| {
        usage_view::info(&h.location()).is_some_and(|info| info.view.top == 7)
    });
    assert_eq!(h.window.config_snapshot().disk_usage.top(), 7);
    assert!(!usage_view::scanning(&h.window, Side::Left));
    assert_eq!(h.widget::<gtk::SpinButton>("usage-top").value_as_int(), 7);
    h.widget::<gtk::DropDown>("usage-mode").set_selected(1);
    h.wait("the remembered mode", &|| {
        h.window.config_snapshot().disk_usage.mode == UsageMode::AnyLevel
    });
    // The dialog, opened after leaving the view, starts with those options.
    h.widget::<gtk::Button>("usage-leave").emit_clicked();
    h.wait("the folder", &|| !usage_view::is_usage(&h.location()));
    h.action("disk-usage");
    h.wait("the dialog", &|| h.find("usage-dialog-start").is_some());
    let top: libadwaita::SpinRow = h.widget("usage-dialog-top");
    assert!((top.value() - 7.0).abs() < f64::EPSILON, "{}", top.value());
    assert_eq!(
        h.widget::<libadwaita::ComboRow>("usage-dialog-mode")
            .selected(),
        1
    );
    h.widget::<gtk::Button>("usage-dialog-cancel")
        .emit_clicked();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_toggles_mode_top_and_size_without_rescanning() {
    let h = Harness::new("diskusagetoggle");
    h.open_usage(h.options(&h.left()));
    let cache = usage_view::cache();
    assert_eq!(cache.len(), 1);
    let first = h.location();

    h.widget::<gtk::DropDown>("usage-mode").set_selected(1);
    // Any level lists folders too, with their path below the scanned folder.
    h.wait("the any-level view", &|| {
        let names = h.names();
        names.len() == 4
            && names.iter().any(|name| name == "big")
            && names.iter().any(|name| name == "big/big1")
            && names[3] == "Others (8 items)"
    });
    assert!(
        h.rows()
            .iter()
            .any(|row| row.entry().is_some_and(|entry| entry.is_dir_like())),
        "a folder row"
    );
    assert!(!usage_view::scanning(&h.window, Side::Left));
    assert_ne!(h.location(), first);

    h.widget::<gtk::SpinButton>("usage-top").set_value(6.0);
    h.wait("six items", &|| {
        let names = h.names();
        names.len() == 7 && names[6] == "Others (5 items)"
    });
    // The controls show the state of the view.
    assert_eq!(h.widget::<gtk::DropDown>("usage-mode").selected(), 1);
    assert_eq!(h.widget::<gtk::SpinButton>("usage-top").value_as_int(), 6);

    h.widget::<gtk::DropDown>("usage-measure").set_selected(1);
    h.wait("the allocated size", &|| {
        // Blocks, not bytes: 300000 bytes take 77 blocks of 4096 bytes or more.
        h.rows()
            .first()
            .is_some_and(|row| row.size() != format_size_iec(400_000))
    });
    assert_eq!(cache.len(), 1, "one tree, three views");
    assert!(!usage_view::scanning(&h.window, Side::Left));
    h.window.dispatch(lcmd_core::Msg::HistoryBack);
    h.wait("the earlier view", &|| {
        h.names().len() == 7
            && h.rows()
                .first()
                .is_some_and(|row| row.size() == format_size_iec(400_000))
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_rescan_shows_what_changed() {
    let h = Harness::new("diskusagerescan");
    h.open_usage(h.options(&h.left()));
    let before = h.info_text();
    write(&h.left().join("added"), 700_000);
    // The cached result is stale until it is rescanned.
    usage_view::start_usage(&h.window, Side::Left, h.options(&h.left()));
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        h.info_text(),
        before,
        "a cached result opens without a scan"
    );
    assert!(!usage_view::scanning(&h.window, Side::Left));
    h.widget::<gtk::Button>("usage-rescan").emit_clicked();
    h.wait("the new scan", &|| {
        h.names().first().is_some_and(|name| name == "added")
    });
    assert!(
        h.info_text().contains(&format_size_iec(1_515_000)),
        "{}",
        h.info_text()
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_target_equals_source_shows_the_real_content_in_the_other_panel() {
    let h = Harness::new("diskusagetarget");
    h.open_usage(h.options(&h.left()));
    let right = || h.window.location(Side::Right);

    // A folder row: its content.
    h.select("medium");
    h.action("target-source");
    h.wait("the folder", &|| {
        right() == Location::local(h.left().join("medium"))
    });
    assert!(usage_view::is_usage(&h.location()), "the usage panel stays");

    // A file (any level lists files too): its folder with the cursor on it.
    h.widget::<gtk::DropDown>("usage-mode").set_selected(1);
    h.wait("the any-level view", &|| {
        h.names().iter().any(|name| name == "big/big1")
    });
    h.select("big/big1");
    h.action("target-source");
    h.wait("the folder of the file", &|| {
        right() == Location::local(h.left().join("big"))
    });
    h.wait("the cursor on the file", &|| {
        h.window
            .panel(Side::Right)
            .selected_entry()
            .is_some_and(|entry| entry.name == "big1")
    });

    // The Others row: the folder the view shows.
    h.select_last();
    h.action("target-source");
    h.wait("the folder of the view", &|| {
        right() == Location::local(h.left())
    });
    assert!(usage_view::is_usage(&h.location()));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_copy_and_delete_act_on_the_real_files_and_update_the_totals() {
    let h = Harness::new("diskusageops");
    h.open_usage(h.options(&h.left()));
    let cache = usage_view::cache();

    // Copy a folder to the other panel.
    h.select("medium");
    h.window.operations().transfer(false);
    h.wait("the copy dialog", &|| h.window.operations().test_has_form());
    h.window.operations().test_submit_copy();
    h.wait("the copy", &|| h.right().join("medium/m").exists());
    h.wait("the job", &|| h.window.operations().test_jobs_idle());
    assert!(h.left().join("medium/m").exists());

    // Delete a file: the totals and shares follow without a scan.
    let before = h.info_text();
    assert!(before.contains(&format_size_iec(815_000)), "{before}");
    h.select("file.bin");
    h.window.operations().delete(true);
    h.wait("the dialog", &|| h.window.operations().test_has_alert());
    h.window.operations().test_confirm_delete();
    h.wait("the file to go", &|| !h.left().join("file.bin").exists());
    h.wait("the job", &|| h.window.operations().test_jobs_idle());
    h.wait("the updated view", &|| {
        h.info_text().contains(&format_size_iec(665_000))
    });
    h.wait("the new rows", &|| {
        h.names() == ["big", "medium", "small", "Others (2 items)"]
    });
    assert!(!usage_view::scanning(&h.window, Side::Left));
    assert_eq!(cache.len(), 1);
    let bars: Vec<_> = h.rows().iter().map(EntryObject::usage_percent).collect();
    assert_eq!(bars, [Some(60), Some(30), Some(8), Some(2)]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_follows_a_symbolic_link_loop_to_the_end() {
    let h = Harness::new("diskusageloop");
    std::os::unix::fs::symlink(h.left(), h.left().join("big/up")).unwrap();
    std::os::unix::fs::symlink(h.left().join("big"), h.left().join("medium/sideways")).unwrap();
    h.action("disk-usage");
    h.wait("the dialog", &|| h.find("usage-dialog-start").is_some());
    h.widget::<libadwaita::EntryRow>("usage-dialog-folder")
        .set_text(&h.left().display().to_string());
    h.widget::<libadwaita::ComboRow>("usage-dialog-links")
        .set_selected(1);
    h.widget::<libadwaita::ComboRow>("usage-dialog-mounts")
        .set_selected(2);
    h.widget::<gtk::Button>("usage-dialog-start").emit_clicked();
    h.wait_for("the usage panel", &|| {
        usage_view::is_usage(&h.location()) && !h.rows().is_empty()
    });
    assert!(!usage_view::scanning(&h.window, Side::Left));
    let config = h.window.config_snapshot().disk_usage;
    assert_eq!(config.links, LinkPolicy::Follow);
    assert_eq!(config.mounts, MountPolicy::Cross);
    // Every directory is counted once.
    assert!(h.names().contains(&"big".to_owned()));
}

impl Harness {
    /// Gives the list of the left panel the keyboard focus (Esc goes to the panel).
    fn focus_list(&self) {
        self.window.panel(Side::Left).focus_list();
        Self::pump(Duration::from_millis(200));
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_others_row_ignores_marks_and_operations() {
    let h = Harness::new("diskusageothers");
    h.open_usage(h.options(&h.left()));
    let root = h.location();
    h.select_last();
    let others = h.window.panel(Side::Left).selected_entry().unwrap();
    assert!(usage_view::is_others_entry(&others));
    // The context menu and the operations do nothing.
    assert!(
        h.window
            .interactions()
            .show_context_menu(Side::Left, Some(&others), (0.0, 0.0))
            .is_none(),
        "no context menu on the Others row"
    );
    h.window.dispatch(lcmd_core::Msg::ToggleMark);
    h.window.dispatch(lcmd_core::Msg::InvertMarks);
    h.window.dispatch(lcmd_core::Msg::MarkMask {
        mask: lcmd_core::Mask::default(),
        marked: true,
    });
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.location(), root);
    let state = h.window.state_snapshot();
    let marks = &state.panel(Side::Left).active_tab().marks;
    assert!(!marks.contains(&others.key()), "the Others row is marked");
    assert_eq!(marks.len(), 3, "the three real items are marked");
    h.window.dispatch(lcmd_core::Msg::ClearMarks);
    assert_eq!(h.window.operation_entries(Side::Left).len(), 0);
    // A real row is still operated on.
    h.select("big");
    assert_eq!(h.window.operation_entries(Side::Left).len(), 1);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_escape_leaves_to_the_folder_and_back_returns() {
    let h = Harness::new("diskusageescape");
    // In a normal folder Esc does nothing.
    h.focus_list();
    h.press(&["Escape"]);
    assert_eq!(h.location(), Location::local(h.left()));
    h.open_usage(h.options(&h.left()));
    let view = h.location();
    h.focus_list();
    h.press(&["Escape"]);
    h.wait("the folder", &|| h.location() == Location::local(h.left()));
    // A normal navigation: Back returns to the results view.
    h.action("history-back");
    h.wait("the view again", &|| h.location() == view);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_escape_cancels_a_rescan_first_and_the_second_leaves() {
    let h = Harness::new("diskusageescapescan");
    let slow = h.slow_root();
    usage_view::start_usage(&h.window, Side::Left, h.options(&slow));
    h.wait_for("the usage panel", &|| {
        usage_view::is_usage(&h.location()) && !h.rows().is_empty()
    });
    let view = h.location();
    h.widget::<gtk::Button>("usage-rescan").emit_clicked();
    h.wait("the rescan", &|| {
        usage_view::scanning(&h.window, Side::Left)
    });
    h.focus_list();
    h.press(&["Escape"]);
    h.wait("the rescan to stop", &|| {
        !usage_view::scanning(&h.window, Side::Left)
    });
    assert_eq!(h.location(), view, "the first Esc only cancels the scan");
    h.press(&["Escape"]);
    h.wait("the folder", &|| h.location() == Location::local(&slow));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_palette_command_and_the_disk_usage_command_leave() {
    let h = Harness::new("diskusageleavecommands");
    h.open_usage(h.options(&h.left()));
    assert!(h.widget::<gtk::Button>("usage-leave").is_visible());
    assert_eq!(
        h.widget::<gtk::Button>("usage-leave")
            .tooltip_text()
            .as_deref(),
        Some("Leave results view (Esc)")
    );
    h.action("leave-results");
    h.wait("the folder", &|| h.location() == Location::local(h.left()));
    // The command does nothing in a normal folder.
    h.action("leave-results");
    Harness::pump(Duration::from_millis(200));
    assert_eq!(h.location(), Location::local(h.left()));

    h.open_usage(h.options(&h.left()));
    h.action("disk-usage");
    h.wait("the folder", &|| h.location() == Location::local(h.left()));
    assert!(h.find("usage-dialog-start").is_none(), "no dialog opens");

    h.open_usage(h.options(&h.left()));
    h.widget::<gtk::Button>("usage-leave").emit_clicked();
    h.wait("the folder", &|| h.location() == Location::local(h.left()));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn results_view_escape_leaves_search_results_and_the_branch_view() {
    let h = Harness::new("resultsviewescape");
    let folder = Location::local(h.left());
    // The branch view.
    crate::tools::branch_view::open(&h.window);
    h.wait("the branch view", &|| {
        crate::tools::branch_view::is_branch(&h.location())
    });
    h.focus_list();
    h.press(&["Escape"]);
    h.wait("the folder", &|| h.location() == folder);

    // Search results fed to the panel.
    let entries: Vec<Entry> = h
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .map(|entry| (**entry).clone())
        .collect();
    let id = "search-test".to_owned();
    crate::search::search_form::register_results(
        &id,
        crate::search::search_form::ResultsInfo {
            form: crate::search::search_form::Form::default(),
            origin: folder.clone(),
        },
    );
    let results = Location::Virtual { id };
    h.window.registry().register(
        results.clone(),
        Arc::new(lcmd_core::MemoryVfs::new(entries)),
    );
    h.window.dispatch(lcmd_core::Msg::Navigate(results.clone()));
    h.wait("the results", &|| {
        h.location() == results && !h.rows().is_empty()
    });
    // No widget has the focus (a dialog or progress window just closed): Esc
    // still leaves, as in every results view.
    gtk::prelude::GtkWindowExt::set_focus(&h.window, gtk::Widget::NONE);
    h.press(&["Escape"]);
    h.wait("the folder", &|| h.location() == folder);
}

fn walk_widgets(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(widget.clone());
    let mut child = widget.first_child();
    while let Some(current) = child {
        walk_widgets(&current, out);
        child = current.next_sibling();
    }
}

/// The horizontal scroll range of the file list of `panel` (0: no horizontal scrolling).
fn list_hscroll(panel: &crate::panel::PanelView) -> f64 {
    let mut all = Vec::new();
    walk_widgets(panel.upcast_ref(), &mut all);
    all.iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::ScrolledWindow>())
        .filter(|scrolled| {
            scrolled.is_mapped() && scrolled.child().is_some_and(|c| c.is::<gtk::ColumnView>())
        })
        .map(|scrolled| {
            let adjustment = scrolled.hadjustment();
            adjustment.upper() - adjustment.page_size()
        })
        .fold(0.0, f64::max)
}

/// Right edge of `widget` in the coordinates of `panel`.
fn right_edge(widget: &gtk::Widget, panel: &crate::panel::PanelView) -> f64 {
    widget
        .compute_bounds(panel)
        .map_or(f64::MAX, |bounds| f64::from(bounds.x() + bounds.width()))
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_panel_fits_a_narrow_window_and_keeps_the_toggles_reachable() {
    let h = Harness::new("diskusagenarrow");
    h.open_usage(h.options(&h.left()));
    // Wide: the whole toggle row is on one line.
    Harness::pump(Duration::from_millis(500));
    let mode: gtk::DropDown = h.widget("usage-mode");
    let measure: gtk::DropDown = h.widget("usage-measure");
    let wide = |h: &Harness| {
        let y = |w: &gtk::Widget| w.compute_bounds(&h.window).map_or(-1.0, |b| b.y());
        (y(mode.upcast_ref()) - y(measure.upcast_ref())).abs() < 2.0
    };
    assert!(wide(&h), "one line of toggles in a wide window");

    h.window.set_default_size(820, 600);
    h.wait("the narrow window", &|| h.window.width() <= 840);
    Harness::pump(Duration::from_millis(500));
    let left = h.window.panel(Side::Left);
    let right = h.window.panel(Side::Right);
    assert!(
        left.width() < h.window.width() * 2 / 3,
        "panels side by side: {} of {}",
        left.width(),
        h.window.width()
    );
    assert!(
        left.width() <= right.width() + 10,
        "usage panel {} wider than the normal panel {}",
        left.width(),
        right.width()
    );
    assert!(
        left.measure(gtk::Orientation::Horizontal, -1).0
            <= right.measure(gtk::Orientation::Horizontal, -1).0 + 60,
        "the usage bar must not raise the minimum width much: {} vs {}",
        left.measure(gtk::Orientation::Horizontal, -1).0,
        right.measure(gtk::Orientation::Horizontal, -1).0
    );
    assert!(
        list_hscroll(left) <= list_hscroll(right) + 1.0,
        "no extra scrolling"
    );
    // Every control lies inside the panel and is shown.
    for name in [
        "usage-mode",
        "usage-top",
        "usage-measure",
        "usage-rescan",
        "usage-leave",
    ] {
        let widget: gtk::Widget = h.widget(name);
        assert!(widget.is_mapped(), "{name} is shown");
        assert!(
            right_edge(&widget, left) <= f64::from(left.width()) + 1.0,
            "{name} reaches outside the panel"
        );
    }
    // They still work.
    h.widget::<gtk::DropDown>("usage-mode").set_selected(1);
    h.wait("the any-level view", &|| {
        h.names().iter().any(|name| name == "big/big1")
    });
    h.widget::<gtk::Button>("usage-leave").emit_clicked();
    h.wait("the folder", &|| !usage_view::is_usage(&h.location()));

    h.window.set_default_size(1200, 800);
    h.wait("the wide window", &|| h.window.width() >= 1100);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_view_is_saved_as_its_real_folder_and_restarts_without_an_error() {
    let h = Harness::new("diskusagesession");
    h.open_usage(h.options(&h.left()));
    assert!(usage_view::is_usage(&h.location()));

    // What the app writes on close.
    let mut window_session = lcmd_core::WindowSession::default();
    crate::application::capture_session(&h.window, &mut window_session);
    let tab = &window_session.panels[0].tabs[0];
    assert_eq!(tab.location.to_location(), Some(Location::local(h.left())));
    for saved in tab.history_back.iter().chain(&tab.history_forward) {
        assert!(
            !matches!(saved.to_location(), Some(Location::Virtual { .. })),
            "dead history entry {saved:?}"
        );
    }
    let text = toml::to_string(&window_session).unwrap();
    assert!(
        !text.contains("virtual") && !text.contains("usage:"),
        "{text}"
    );

    // A session file of an older version holds the dead location.
    window_session.panels[0].tabs[0].location =
        lcmd_core::SessionLocation::from_location(&Location::Virtual {
            id: "usage:3".into(),
        });
    window_session.panels[0].tabs[0].history_back =
        vec![lcmd_core::SessionLocation::from_location(
            &Location::Virtual {
                id: "usage:2".into(),
            },
        )];
    let home = Location::local(h.right());
    let mut session = lcmd_core::Session::default();
    session.windows = vec![window_session];
    crate::application::repair_session(&mut session, &lcmd_core::Config::default(), &home);

    // A new window from that session shows a real folder without an error.
    let state = crate::application::restored_state(&session.windows[0], &home);
    let store = ConfigStore::open(Some(&h.root.join("config"))).unwrap();
    let config = store.config().clone();
    let app = h
        .window
        .application()
        .and_downcast::<libadwaita::Application>()
        .unwrap();
    let second = LcmdWindow::new(
        &app,
        state,
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    second.set_default_size(1000, 700);
    second.present();
    h.wait("the real folder listed", &|| {
        second.location(Side::Left) == home
            && matches!(
                second.state_snapshot().active_tab().load,
                lcmd_core::LoadState::Loaded { .. }
            )
    });
    assert!(
        second
            .state_snapshot()
            .active_tab()
            .history
            .back_entries()
            .all(|entry| !matches!(entry, Location::Virtual { .. }))
    );
    second.close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_others_opens_the_next_pages() {
    let h = Harness::new("diskusagepages");
    // Seven files of 70..10 kB, three per page.
    let folder = h.root.join("pages");
    for (name, kb) in [
        ("a", 70),
        ("b", 60),
        ("c", 50),
        ("d", 40),
        ("e", 30),
        ("f", 20),
        ("g", 10),
    ] {
        write(&folder.join(name), kb * 1000);
    }
    h.open_usage(h.options(&folder));
    let first = h.location();
    assert_eq!(h.names(), ["a", "b", "c", "Others (4 items)"]);

    // Enter on Others: ranks 4 to 6 and Others with the last one.
    h.select_last();
    h.window.activate_selected();
    h.wait("page 2", &|| {
        h.names() == ["d", "e", "f", "Others (1 item)"]
    });
    let second = h.location();
    assert_ne!(second, first);
    assert!(
        h.info_text().contains("Items 4\u{2013}6 of 7"),
        "{}",
        h.info_text()
    );
    crate::places::gui_tests::places_tests::screenshot("disk-usage-page-two");

    // Right on Others: rank 7, no Others row.
    h.select_last();
    h.window.panel(Side::Left).focus_list();
    h.press(&["Right"]);
    h.wait("page 3", &|| h.names() == ["g"]);
    assert!(
        h.info_text().contains("Items 7\u{2013}7 of 7"),
        "{}",
        h.info_text()
    );

    // Left: page 2 with the cursor on Others; Backspace: page 1 with the cursor on Others.
    h.press(&["Left"]);
    h.wait("back on page 2", &|| {
        h.location() == second && h.names().len() == 4
    });
    h.wait("the cursor on Others", &|| {
        h.window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| usage_view::is_others_entry(&entry))
    });
    h.action("parent");
    h.wait("back on page 1", &|| {
        h.location() == first && h.names().len() == 4
    });
    h.wait("the cursor on Others", &|| {
        h.window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| usage_view::is_others_entry(&entry))
    });
    assert!(h.info_text().contains("7 items"), "{}", h.info_text());
}

/// The widths of the Full view's columns, in view order.
fn column_widths(panel: &crate::panel::PanelView) -> Vec<i32> {
    let columns = panel.view().columns();
    (0..columns.n_items())
        .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
        .map(|column| column.fixed_width())
        .collect()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn size_units_setting_updates_panel_status_bar_and_disk_usage_live() {
    let h = Harness::new("sizeunitslive");
    let panel = h.window.panel(Side::Left);
    let row_size = |name: &str| {
        h.rows()
            .iter()
            .find(|row| row.entry().is_some_and(|entry| entry.name == name))
            .map_or_else(
                || panic!("no row {name}: {:?}", h.names()),
                EntryObject::size,
            )
    };
    // file.bin is 150 000 bytes. Mark it: the status bar counts the marked size.
    let key = h
        .rows()
        .iter()
        .find_map(|row| row.entry().filter(|entry| entry.name == "file.bin"))
        .unwrap()
        .key();
    h.window.dispatch(lcmd_core::Msg::ToggleMarkEntry(key));
    h.wait("the mark", &|| panel.status_text().contains("146 KiB"));
    assert_eq!(row_size("file.bin"), "146 KiB");
    let default_widths = column_widths(panel);

    let cases = [
        ("auto_si", "150 kB", "150 kB"),
        ("bytes", "150\u{202f}000 B", "150\u{202f}000 B"),
        ("fixed_mib", "0.14 MiB", "0.14 MiB"),
        ("fixed_gib", "<0.01 GiB", "<0.01 GiB"),
        ("fixed_kib", "146.5 KiB", "146.5 KiB"),
    ];
    let mut widths = Vec::new();
    for (value, row, status) in cases {
        h.window
            .save_config_setting("general.size_units", &value)
            .unwrap();
        h.wait(value, &|| row_size("file.bin") == row);
        h.wait("status bar", &|| panel.status_text().contains(status));
        Harness::pump(Duration::from_millis(400));
        if value == "fixed_mib" {
            crate::places::gui_tests::places_tests::screenshot("size-units-always-mib");
        }
        widths.push((value, column_widths(panel)));
    }
    // The size column adapts: "1 125 899 906 842 624 B" needs far more room than
    // "1023 PiB", "<0.01 GiB" less than the automatic samples.
    let size_width = |widths: &[i32]| widths[2];
    let bytes_width = size_width(&widths[1].1);
    assert!(
        bytes_width > size_width(&default_widths),
        "{bytes_width} > {}",
        size_width(&default_widths)
    );
    assert_ne!(size_width(&widths[3].1), bytes_width, "{widths:?}");

    // The disk usage view: rows, bar text and the Others row follow.
    h.window
        .save_config_setting("general.size_units", &"auto_iec")
        .unwrap();
    h.open_usage(h.options(&h.left()));
    assert_eq!(row_size("big"), "391 KiB");
    h.window
        .save_config_setting("general.size_units", &"fixed_mib")
        .unwrap();
    h.wait("usage rows", &|| row_size("big") == "0.38 MiB");
    h.wait("usage info", &|| {
        h.info_text()
            .contains(&lcmd_core::SizeFormat::FixedMib.format(815_000))
    });
    assert_eq!(h.rows()[3].size(), "0.06 MiB");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn branch_view_sorts_by_full_path_with_the_panel_sort() {
    let h = Harness::new("branchsort");
    h.window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    crate::tools::branch_view::open(&h.window);
    let paths = || -> Vec<String> {
        let root = Location::local(h.left());
        h.rows()
            .iter()
            .filter_map(EntryObject::entry)
            .map(|entry| lcmd_core::relative_path(&root, &entry))
            .collect()
    };
    h.wait("the branch listing", &|| {
        crate::tools::branch_view::is_branch(&h.location()) && paths().len() == 11
    });
    // The panel's sort (name, ascending, folders first) orders by full path.
    assert_eq!(
        paths(),
        [
            "big",
            "big/big1",
            "big/big2",
            "medium",
            "medium/m",
            "small",
            "small/s",
            "tiny",
            "tiny/t",
            "file.bin",
            "tinier.txt"
        ]
    );
    // A sort change applies live.
    h.window
        .dispatch(lcmd_core::Msg::SetSort(lcmd_core::SortSpec {
            ascending: false,
            ..lcmd_core::SortSpec::default()
        }));
    h.wait("the descending order", &|| {
        paths().first().map(String::as_str) == Some("tiny")
    });
    assert_eq!(
        paths(),
        [
            "tiny",
            "tiny/t",
            "small",
            "small/s",
            "medium",
            "medium/m",
            "big",
            "big/big2",
            "big/big1",
            "tinier.txt",
            "file.bin"
        ]
    );
}

impl Harness {
    /// A ZIP and a VHD disk image, both big enough to be among the biggest items.
    fn write_archives(&self) {
        crate::tests::test_input::write_zip(
            &self.left().join("pack.zip"),
            &[
                ("pad.bin", "x".repeat(600_000)),
                ("docs/a.txt", "a".to_owned()),
            ],
        );
        let volume = fat_builder::FatBuilder::floppy()
            .label("TEST DISK")
            .dir("DOCS")
            .file("DOCS/A.TXT", b"a")
            .file("README.TXT", b"readme")
            .build()
            .bytes;
        std::fs::write(
            self.left().join("disk.vhd"),
            vdisk_builder::MbrDisk::new()
                .primary(0x01, 2048, &volume)
                .build()
                .bytes,
        )
        .unwrap();
    }

    fn cursor_name(&self) -> Option<String> {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    fn in_archive_of(&self, name: &str) -> bool {
        matches!(
            self.location(),
            Location::Archive { container, inner }
                if inner.0.as_os_str().is_empty()
                    && *container == Location::local(self.left().join(name))
        )
    }

    /// Enters `name` from the usage view, goes one folder deeper, and leaves with
    /// `leave` twice. `leave` is "parent" (Backspace) or "dotdot" (the ".." row).
    fn enter_and_leave(&self, name: &str, root: &Location, leave: &str) {
        self.select(name);
        self.window.activate_selected();
        self.wait("the archive root", &|| {
            self.in_archive_of(name) && self.names().iter().any(|row| row != "..")
        });
        let folder = self
            .rows()
            .iter()
            .filter_map(EntryObject::entry)
            .find(|entry| entry.is_dir_like())
            .unwrap_or_else(|| panic!("no folder in {name}: {:?}", self.names()))
            .name
            .to_string_lossy()
            .into_owned();
        self.select(&folder);
        self.window.activate_selected();
        self.wait("one folder deeper", &|| {
            matches!(self.location(), Location::Archive { inner, .. }
                if !inner.0.as_os_str().is_empty())
        });
        for step in 0..2 {
            if leave == "dotdot" {
                self.window.panel(Side::Left).selection().set_selected(0);
                self.window.activate_selected();
            } else {
                self.action("parent");
            }
            if step == 0 {
                self.wait("the archive root again", &|| self.in_archive_of(name));
            }
        }
        self.wait("the usage view again", &|| {
            self.location() == *root && !self.names().is_empty()
        });
        self.wait("the cursor on the archive", &|| {
            self.cursor_name().as_deref() == Some(name)
        });
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_leaving_an_archive_returns_to_the_usage_view() {
    let h = Harness::new("diskusagearchivereturn");
    h.write_archives();
    for leave in ["parent", "dotdot"] {
        let mut options = h.options(&h.left());
        options.top = 5;
        h.open_usage(options);
        let root = h.location();
        for name in ["pack.zip", "disk.vhd"] {
            h.enter_and_leave(name, &root, leave);
        }
        // Back from the usage view returns into the archive, like for folders.
        h.action("history-back");
        h.wait("the archive again", &|| h.in_archive_of("disk.vhd"));
        h.action("history-forward");
        h.wait("the usage view", &|| h.location() == root);
        // Leave the usage view for the next round.
        h.window
            .dispatch(lcmd_core::Msg::Navigate(Location::local(h.left())));
        h.wait("the folder", &|| h.location() == Location::local(h.left()));
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_leaving_an_archive_without_its_result_opens_the_folder() {
    let h = Harness::new("diskusagearchivegone");
    h.write_archives();
    let mut options = h.options(&h.left());
    options.top = 5;
    h.open_usage(options);
    h.select("pack.zip");
    h.window.activate_selected();
    h.wait("the archive", &|| h.in_archive_of("pack.zip"));
    usage_view::cache().clear();
    h.action("parent");
    h.wait("the real folder", &|| {
        h.location() == Location::local(h.left())
    });
    h.wait("the cursor on the archive", &|| {
        h.cursor_name().as_deref() == Some("pack.zip")
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn leaving_an_archive_from_a_normal_listing_still_opens_its_folder() {
    let h = Harness::new("diskusagearchivenormal");
    h.write_archives();
    let left = Location::local(h.left());
    h.window.dispatch(lcmd_core::Msg::Navigate(left.clone()));
    h.select("pack.zip");
    h.window.activate_selected();
    h.wait("the archive", &|| h.in_archive_of("pack.zip"));
    h.action("parent");
    h.wait("the folder", &|| h.location() == left);
    h.wait("the cursor on the archive", &|| {
        h.cursor_name().as_deref() == Some("pack.zip")
    });
}

impl Harness {
    /// Waits until `side` of `window` lists the result, with nothing left running.
    fn wait_for_result(&self, window: &LcmdWindow, side: Side) {
        self.wait("the usage panel", &|| {
            usage_view::is_usage(&window.location(side)) && !usage_view::scan_running()
        });
    }

    /// Starts a slow scan in the left panel and waits for its progress.
    fn start_slow_scan(&self) {
        let slow = self.slow_root();
        usage_view::start_usage(&self.window, Side::Left, self.options(&slow));
        self.wait("the scan to show", &|| {
            usage_view::scanning(&self.window, Side::Left)
                && self.window.panel(Side::Left).usage_scan_shown()
        });
    }

    fn left_tab(&self) -> u64 {
        self.window.with_active_tab(Side::Left, |tab| tab.id)
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_scan_follows_its_tab_to_the_other_panel() {
    let h = Harness::new("diskusagemovetab");
    h.start_slow_scan();
    let tab_id = h.left_tab();
    h.window.dispatch(lcmd_core::Msg::MoveTab {
        from: Side::Left,
        to: Side::Right,
        tab_id,
        position: 1,
    });
    h.wait("the scan in the right panel", &|| {
        usage_view::scanning(&h.window, Side::Right)
    });
    h.wait("the progress in the right panel", &|| {
        h.window.panel(Side::Right).usage_scan_shown()
    });
    assert!(!h.window.panel(Side::Left).usage_scan_shown());
    h.wait_for_result(&h.window, Side::Right);
    assert!(!usage_view::is_usage(&h.location()));
    assert!(!h.window.panel(Side::Right).usage_scan_shown());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_scan_follows_its_tab_when_the_panels_are_swapped() {
    let h = Harness::new("diskusageswap");
    h.start_slow_scan();
    h.window.dispatch(lcmd_core::Msg::SwapPanels);
    h.wait("the progress in the right panel", &|| {
        h.window.panel(Side::Right).usage_scan_shown()
    });
    assert!(!h.window.panel(Side::Left).usage_scan_shown());
    h.wait_for_result(&h.window, Side::Right);
    assert!(!usage_view::is_usage(&h.location()));
    assert!(!h.window.panel(Side::Right).usage_scan_shown());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_scan_follows_its_tab_to_a_new_window() {
    let h = Harness::new("diskusagenewwindow");
    h.start_slow_scan();
    let window = h
        .window
        .move_tab_to_new_window(Side::Left, h.left_tab())
        .expect("a new window");
    h.wait("the progress in the new window", &|| {
        window.panel(Side::Left).usage_scan_shown()
    });
    assert!(!h.window.panel(Side::Left).usage_scan_shown());
    h.wait_for_result(&window, Side::Left);
    assert!(!usage_view::is_usage(&h.location()));
    assert!(!window.panel(Side::Left).usage_scan_shown());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn disk_usage_scan_stops_when_its_tab_is_closed() {
    let h = Harness::new("diskusageclosetab");
    h.window.dispatch(lcmd_core::Msg::OpenTab);
    h.start_slow_scan();
    h.action("close-tab");
    h.wait("the scan to stop", &|| !usage_view::scan_running());
    Harness::pump(Duration::from_millis(500));
    assert!(usage_view::cache().is_empty());
    assert!(!usage_view::is_usage(&h.location()));
}

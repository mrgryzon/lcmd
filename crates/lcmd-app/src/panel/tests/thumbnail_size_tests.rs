//! GUI tests of the thumbnail size: Ctrl+plus, Ctrl+minus and Ctrl+/ in the
//! Thumbnails view, the Preferences row, the bounds, the keys that belong to
//! text entries and the other views. Ignored: each runs in its own process on an
//! isolated X11 display.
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
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A left panel with 60 pictures in the Thumbnails view and a right panel.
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
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let picture =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 600, 400)
                .unwrap();
        picture.fill(0x3366_ccff);
        let bytes = picture.save_to_bufferv("png", &[]).unwrap();
        for index in 0..60 {
            std::fs::write(left.join(format!("picture-{index:02}.png")), &bytes).unwrap();
        }
        std::fs::write(right.join("note.txt"), "x").unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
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
            directory,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness
            .window
            .dispatch(Msg::SetViewMode("thumbnails".into()));
        harness.wait("thumbnails listed", &|| {
            let panel = harness.window.panel(Side::Left);
            panel.is_thumbnail_mode() && panel.entries().len() >= 60
        });
        harness.wait("grid focused", &|| {
            harness
                .window
                .panel(Side::Left)
                .grid()
                .state_flags()
                .contains(gtk::StateFlags::FOCUS_WITHIN)
        });
        harness.wait("tiles", &|| !harness.tile_sizes().is_empty());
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

    /// Real XTEST keys.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(400));
    }

    /// The size in the configuration of the running window.
    fn size(&self) -> u32 {
        self.window.config_snapshot().appearance.thumbnail_size
    }

    /// The size saved on disk, read back by a new store.
    fn saved_size(&self) -> u32 {
        ConfigStore::open(Some(&self.directory.join("config")))
            .unwrap()
            .config()
            .appearance
            .thumbnail_size
    }

    /// The picture sizes of all tiles of the left grid that are built.
    fn tile_sizes(&self) -> Vec<i32> {
        let mut all = Vec::new();
        collect(self.window.panel(Side::Left).grid().upcast_ref(), &mut all);
        all.iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Image>())
            .filter(|image| image.has_css_class("lcmd-file-icon"))
            .map(gtk::Image::pixel_size)
            .collect()
    }

    /// Waits until every built tile has the picture size `size`.
    fn wait_for_tiles(&self, size: u32) {
        let expected = i32::try_from(size).unwrap();
        self.wait(&format!("tiles of {size} pixels"), &|| {
            let sizes = self.tile_sizes();
            !sizes.is_empty() && sizes.iter().all(|found| *found == expected)
        });
    }

    fn marks(&self) -> usize {
        self.window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .marks
            .len()
    }

    fn toasts(&self) -> Vec<String> {
        fn gather(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                gather(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        gather(self.window.upcast_ref(), false, &mut found);
        found
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn keys_step_the_thumbnail_size_save_it_and_stop_at_the_ends() {
    let h = Harness::new("thumbsizekeys");
    assert_eq!(h.size(), 128);
    h.wait_for_tiles(128);

    // Larger: Ctrl+plus (Ctrl+Shift+equal on most keyboards).
    h.press(&["Control_L+Shift_L+plus"]);
    assert_eq!(h.size(), 160);
    h.press(&["Control_L+minus"]);
    assert_eq!(h.size(), 128);
    // Ctrl+equal (Ctrl+plus without Shift) and the keypad plus.
    h.press(&["Control_L+equal"]);
    assert_eq!(h.size(), 160);
    h.wait_for_tiles(160);
    h.press(&["Control_L+KP_Add"]);
    assert_eq!(h.size(), 192);
    h.wait_for_tiles(192);
    assert_eq!(h.saved_size(), 192, "saved, so it survives a restart");

    // Smaller: Ctrl+minus and the keypad minus.
    h.press(&["Control_L+minus"]);
    assert_eq!(h.size(), 160);
    h.press(&["Control_L+KP_Subtract"]);
    assert_eq!(h.size(), 128);
    h.wait_for_tiles(128);

    // Reset from anywhere in the list of steps.
    h.press(&[
        "Control_L+equal",
        "Control_L+equal",
        "Control_L+equal",
        "Control_L+equal",
    ]);
    assert_eq!(h.size(), 384);
    h.press(&["Control_L+slash"]);
    assert_eq!(h.size(), 128);
    h.wait_for_tiles(128);
    assert_eq!(h.saved_size(), 128);

    // No step beyond the smallest and the largest size.
    for _ in 0..6 {
        h.press(&["Control_L+minus"]);
    }
    assert_eq!(h.size(), 48);
    h.wait_for_tiles(48);
    h.press(&["Control_L+minus"]);
    assert_eq!(h.size(), 48);
    for _ in 0..9 {
        h.press(&["Control_L+equal"]);
    }
    assert_eq!(h.size(), 512);
    h.wait_for_tiles(512);
    h.press(&["Control_L+equal"]);
    assert_eq!(h.size(), 512);
    assert_eq!(h.saved_size(), 512);
    // The mark commands on the plain keypad keys are untouched.
    assert_eq!(h.marks(), 0);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ctrl_slash_resets_the_size_and_does_not_select_all() {
    let h = Harness::new("thumbsizeslash");
    h.window
        .save_config_setting("appearance.thumbnail_size", &256_u32)
        .unwrap();
    h.wait_for_tiles(256);
    h.press(&["Control_L+slash"]);
    assert_eq!(h.size(), 128);
    h.wait_for_tiles(128);
    // GTK binds Ctrl+/ to "select all" in lists; the command wins.
    assert_eq!(h.marks(), 0, "nothing is marked");
    // Ctrl+A is still the mark command, so the marks are observable.
    gio::prelude::ActionGroupExt::activate_action(&h.window, "mark-all", None);
    Harness::pump(Duration::from_millis(300));
    assert!(h.marks() >= 60);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn changing_the_size_keeps_the_cursor_and_the_scroll_position() {
    let h = Harness::new("thumbsizescroll");
    h.press(&["End"]);
    let panel = h.window.panel(Side::Left);
    let last = panel.selected_entry().unwrap().name.clone();
    let adjustment = panel.grid().vadjustment().unwrap();
    h.wait("the list scrolled to the end", &|| {
        adjustment.value() > 100.0
    });
    for key in ["Control_L+equal", "Control_L+minus", "Control_L+minus"] {
        h.press(&[key]);
        assert_eq!(
            panel.selected_entry().unwrap().name,
            last,
            "the cursor stays after {key}"
        );
        h.wait(
            "the cursor row is in view, not the top of the list",
            &|| adjustment.value() > 100.0,
        );
        assert!(
            panel
                .grid()
                .state_flags()
                .contains(gtk::StateFlags::FOCUS_WITHIN),
            "the grid keeps the focus after {key}"
        );
    }
    // Arrow keys still work from there.
    h.press(&["Up"]);
    assert_ne!(panel.selected_entry().unwrap().name, last);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_row_changes_the_grid_live_and_follows_the_keys() {
    let h = Harness::new("thumbsizeprefs");
    let (close, root) = crate::settings::test_open_page(&h.window, "appearance");
    Harness::pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
        .find(|row| row.title() == "Thumbnail size")
        .expect("thumbnail size row")
        .clone();
    let model = row.model().unwrap();
    let labels = (0..model.n_items())
        .map(|index| {
            model
                .item(index)
                .and_downcast::<gtk::StringObject>()
                .unwrap()
                .string()
                .to_string()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            "48 px", "64 px", "96 px", "128 px", "160 px", "192 px", "256 px", "384 px", "512 px"
        ]
    );
    assert_eq!(row.selected(), 3, "the default size is selected");
    row.set_selected(6);
    h.wait("the size is saved", &|| h.size() == 256);
    h.wait_for_tiles(256);
    assert_eq!(h.saved_size(), 256);
    row.set_selected(1);
    h.wait_for_tiles(64);
    close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn text_entries_keep_their_keys() {
    let h = Harness::new("thumbsizeentries");
    // The quick filter entry.
    h.press(&["Control_L+s"]);
    h.wait("quick filter focused", &|| {
        h.window.quick_filter_has_focus()
    });
    h.press(&["Control_L+equal", "Control_L+minus", "Control_L+slash"]);
    assert_eq!(h.size(), 128, "the quick filter keeps its keys");
    h.press(&["Escape"]);
    // The path bar.
    h.press(&["Control_L+l"]);
    h.press(&["Control_L+equal", "Control_L+equal", "Control_L+slash"]);
    assert_eq!(h.size(), 128, "the path bar keeps its keys");
    h.press(&["Escape"]);
    // And the panel gets them again.
    h.press(&["Control_L+equal"]);
    assert_eq!(h.size(), 160);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn other_views_leave_the_size_alone_and_say_where_it_works() {
    let h = Harness::new("thumbsizeviews");
    h.window.dispatch(Msg::SetViewMode("full".into()));
    h.wait("full view", &|| {
        !h.window.panel(Side::Left).is_thumbnail_mode()
    });
    h.press(&["Control_L+equal"]);
    assert_eq!(h.size(), 128);
    h.wait("the toast", &|| {
        h.toasts()
            .iter()
            .any(|toast| toast == "The thumbnail size can be changed in the Thumbnails view.")
    });
    h.press(&["Control_L+slash"]);
    assert_eq!(h.size(), 128);
    assert_eq!(h.marks(), 0);
    // Back in the Thumbnails view the keys work again.
    h.window.dispatch(Msg::SetViewMode("thumbnails".into()));
    h.wait("thumbnails again", &|| {
        h.window.panel(Side::Left).is_thumbnail_mode()
    });
    h.press(&["Control_L+equal"]);
    assert_eq!(h.size(), 160);
}

//! GUI tests of the entry with a history list (the Copy, Move, Unpack and Pack dialogs). Ignored: it must run in its own process on an
//! isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::{
    dialogs::history_entry::HISTORY_LIMIT,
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
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::remove_dir_all(work.join("sub")).unwrap();
        let data = work.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("a.txt"), "plain text ".repeat(5000)).unwrap();
        std::fs::write(
            data.join("b.bin"),
            (0..=255u8).cycle().take(70_000).collect::<Vec<_>>(),
        )
        .unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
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
        harness.press(&[]);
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    /// A widget of the open dialog (or its popovers) by widget name.
    fn find(&self, name: &str) -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            if let Some(popover) = widget
                .downcast_ref::<gtk::MenuButton>()
                .and_then(gtk::MenuButton::popover)
                && let Some(found) = walk(popover.upcast_ref(), name)
            {
                return Some(found);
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

    fn open_dialog(&self, kind: &str, name: &str) {
        self.window
            .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        self.window.panel(Side::Left).view().grab_focus();
        match kind {
            "copy" => self.window.operations().transfer(false),
            "unpack" => self.window.operations().unpack(),
            _ => self.window.operations().pack(),
        }
        self.wait("dialog", &|| self.find(name).is_some());
        Self::pump(Duration::from_millis(300));
    }

    fn entry(&self, name: &str) -> gtk::Entry {
        self.find(name)
            .and_then(|widget| widget.downcast::<gtk::Entry>().ok())
            .unwrap_or_else(|| panic!("missing entry {name}"))
    }

    /// The popover that holds the list of the history entry `entry`.
    fn popover(entry: &gtk::Entry) -> gtk::Popover {
        entry
            .parent()
            .and_then(|root| root.last_child())
            .and_downcast::<gtk::Popover>()
            .expect("popover next to the entry")
    }

    fn rows(entry: &gtk::Entry) -> Vec<String> {
        fn find_list(widget: &gtk::Widget) -> Option<gtk::ListView> {
            if let Some(list) = widget.downcast_ref::<gtk::ListView>() {
                return Some(list.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find_list(&current) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        let list = find_list(Self::popover(entry).upcast_ref()).expect("list");
        let model = list.model().expect("model");
        (0..model.n_items())
            .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
            .map(|item| item.string().to_string())
            .collect()
    }

    /// Clicks the middle of `widget` with the real pointer.
    fn click(&self, widget: &impl IsA<gtk::Widget>) {
        let widget = widget.upcast_ref::<gtk::Widget>();
        // The list of earlier entries is a popover: a surface of its own,
        // placed relative to the window's surface.
        let popover = widget
            .native()
            .and_then(|native| native.dynamic_cast::<gtk::Popover>().ok());
        let (bounds, (x, y)) = if let Some(popover) = popover {
            let popup = popover
                .surface()
                .and_downcast::<gtk::gdk::Popup>()
                .expect("popup surface");
            let (dx, dy) = popover.surface_transform();
            (
                widget.compute_bounds(&popover).expect("bounds in the list"),
                (
                    f64::from(popup.position_x()) + dx,
                    f64::from(popup.position_y()) + dy,
                ),
            )
        } else {
            (
                widget.compute_bounds(&self.window).expect("bounds"),
                crate::tests::test_input::surface_offset(&self.window),
            )
        };
        let status = crate::tests::test_input::command("send_click")
            .arg(format!("{}", x + f64::from(bounds.center().x())))
            .arg(format!("{}", y + f64::from(bounds.center().y())))
            .status()
            .expect("python3");
        assert!(status.success(), "click injection failed");
        Self::pump(Duration::from_millis(300));
    }

    /// The first label under `widget` that shows `text`.
    fn label(widget: &gtk::Widget, text: &str) -> Option<gtk::Label> {
        if let Some(label) = widget.downcast_ref::<gtk::Label>()
            && label.label() == text
        {
            return Some(label.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = Self::label(&current, text) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    fn arrow(entry: &gtk::Entry) -> gtk::Button {
        entry
            .next_sibling()
            .and_downcast::<gtk::Button>()
            .expect("arrow button")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn history() -> Vec<String> {
    vec!["/tmp/lcmd-hist-b".to_owned(), "/tmp/lcmd-hist-a".to_owned()]
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn copy_dialog_target_has_a_history_list_that_the_keyboard_drives() {
    let h = Harness::new("historyentry");
    let ops = h.window.operations().clone();
    ops.set_history(history());
    h.open_dialog("copy", "transfer-target");
    let entry = h.entry("transfer-target");
    let popover = Harness::popover(&entry);
    assert!(!popover.is_visible());
    assert!(Harness::arrow(&entry).is_sensitive());
    assert_eq!(entry.accessible_role(), gtk::AccessibleRole::ComboBox);
    entry.grab_focus();
    Harness::pump(Duration::from_millis(200));

    // Alt+Down opens the list, as wide as the entry, with the history.
    h.press(&["Alt_L+Down"]);
    assert!(popover.is_visible(), "Alt+Down opens the list");
    assert_eq!(Harness::rows(&entry), history());
    let root = entry.parent().unwrap();
    // The list itself is as wide as the entry (the popover surface may add margins).
    assert_eq!(popover.child().expect("list").width(), root.width());
    crate::places::gui_tests::places_tests::screenshot("history-entry-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(300));
    crate::places::gui_tests::places_tests::screenshot("history-entry-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);

    // Down, Down, Enter: the second row is in the entry, the list is closed,
    // the dialog is still open and nothing was started.
    h.press(&["Down", "Down", "Return"]);
    assert!(!popover.is_visible(), "Enter closes the list");
    assert_eq!(entry.text(), "/tmp/lcmd-hist-a");
    assert!(
        h.find("transfer-target").is_some(),
        "Enter keeps the dialog"
    );
    assert!(
        ops.jobs.borrow().is_empty(),
        "Enter in the list starts no job"
    );

    // F4 opens it, Up from nothing selects the last row, Escape closes only the list.
    h.press(&["F4"]);
    assert!(popover.is_visible(), "F4 opens the list");
    h.press(&["Up"]);
    h.press(&["Escape"]);
    assert!(!popover.is_visible(), "Escape closes the list");
    assert!(
        h.find("transfer-target").is_some(),
        "Escape keeps the dialog"
    );
    assert_eq!(entry.text(), "/tmp/lcmd-hist-a", "Escape picks nothing");

    // Typing narrows the open list.
    entry.set_text("hist-");
    h.press(&["End", "Alt_L+Down"]);
    assert_eq!(Harness::rows(&entry).len(), 2);
    h.press(&["a"]);
    assert_eq!(entry.text(), "hist-a");
    assert_eq!(Harness::rows(&entry), ["/tmp/lcmd-hist-a"]);
    assert!(popover.is_visible());
    h.press(&["x"]);
    assert!(
        !popover.is_visible(),
        "no history entry matches {}",
        entry.text()
    );

    // Reopened, then Escape leaves the list and once more the dialog.
    entry.set_text("");
    h.press(&["Alt_L+Down"]);
    assert!(popover.is_visible());
    // Escape again leaves the list, once more the dialog.
    h.press(&["Escape"]);
    assert!(h.find("transfer-target").is_some());
    h.press(&["Escape"]);
    h.wait("dialog closed", &|| h.find("transfer-target").is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn history_arrow_is_insensitive_without_history_and_the_target_is_remembered() {
    let h = Harness::new("historyempty");
    let ops = h.window.operations().clone();
    h.open_dialog("copy", "transfer-target");
    let entry = h.entry("transfer-target");
    let arrow = Harness::arrow(&entry);
    assert!(!arrow.is_sensitive(), "no history, no list");
    assert!(arrow.tooltip_text().is_some_and(|tip| !tip.is_empty()));
    entry.grab_focus();
    h.press(&["Alt_L+Down"]);
    assert!(!Harness::popover(&entry).is_visible());
    // A copy puts its target into the history.
    let target = h.directory.join("copy-target");
    std::fs::create_dir_all(&target).unwrap();
    entry.set_text(target.to_str().unwrap());
    h.press(&["Return"]);
    h.wait("dialog closed", &|| h.find("transfer-target").is_none());
    assert_eq!(ops.history(), [target.to_str().unwrap()]);
    h.open_dialog("copy", "transfer-target");
    assert!(Harness::arrow(&h.entry("transfer-target")).is_sensitive());
    assert!(ops.history().len() <= HISTORY_LIMIT);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn unpack_and_pack_dialogs_use_the_history_entry() {
    let h = Harness::new("historyunpack");
    let ops = h.window.operations().clone();
    ops.set_dialog_histories(
        vec!["/tmp/lcmd-unpack".to_owned()],
        vec!["/tmp/lcmd-pack.zip".to_owned()],
    );
    // Unpack: an archive under the cursor.
    let archive = h.directory.join("work").join("aaa.zip");
    std::fs::write(&archive, b"PK").unwrap();
    h.window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    h.wait("archive listed", &|| {
        super::super::select(&h.window, Side::Left, &archive)
    });
    h.window.operations().unpack();
    h.wait("unpack dialog", &|| h.find("unpack-target").is_some());
    let target = h.entry("unpack-target");
    target.grab_focus();
    Harness::pump(Duration::from_millis(300));
    h.press(&["Alt_L+Down", "Down", "Return"]);
    assert_eq!(target.text(), "/tmp/lcmd-unpack");
    assert!(
        h.find("unpack-target").is_some(),
        "Enter keeps the Unpack dialog"
    );
    h.press(&["Escape"]);
    h.wait("unpack closed", &|| h.find("unpack-target").is_none());

    h.open_dialog("pack", "pack-path");
    let path = h.entry("pack-path");
    path.grab_focus();
    Harness::pump(Duration::from_millis(300));
    h.press(&["Alt_L+Down", "Down", "Return"]);
    assert_eq!(path.text(), "/tmp/lcmd-pack.zip");
    assert!(h.find("pack-path").is_some(), "Enter keeps the Pack dialog");
    h.press(&["Escape"]);
    h.wait("pack closed", &|| h.find("pack-path").is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_click_picks_a_row_and_a_click_elsewhere_in_the_dialog_closes_the_list() {
    let h = Harness::new("historyclick");
    h.window.operations().set_history(history());
    h.open_dialog("copy", "transfer-target");
    let entry = h.entry("transfer-target");
    let popover = Harness::popover(&entry);
    entry.grab_focus();
    Harness::pump(Duration::from_millis(200));

    h.press(&["Alt_L+Down"]);
    assert!(popover.is_visible(), "Alt+Down opens the list");
    let row = Harness::label(popover.upcast_ref(), "/tmp/lcmd-hist-a").expect("row");
    h.click(&row);
    assert_eq!(entry.text(), "/tmp/lcmd-hist-a", "a click picks the row");
    assert!(!popover.is_visible());

    // A plain label takes no focus, so only the click itself can close the list.
    h.press(&["Alt_L+Down"]);
    assert!(popover.is_visible());
    let label = Harness::label(h.window.upcast_ref(), "Overwrite").expect("label");
    h.click(&label);
    assert!(!popover.is_visible(), "a click elsewhere closes the list");
    assert!(h.find("transfer-target").is_some(), "the dialog stays");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn free_space_of_both_panels_is_read_again_after_a_copy() {
    let harness = Harness::new("spaceafterjob");
    let target = harness.directory.join("target");
    std::fs::create_dir_all(&target).unwrap();
    harness
        .window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
    harness
        .window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(&target)));
    harness.wait("target shown", &|| {
        harness
            .window
            .panel(Side::Right)
            .space_info()
            .contains("free")
    });
    harness.open_dialog("copy", "transfer-target");
    for side in [Side::Left, Side::Right] {
        harness.window.panel(side).set_space_info("old figure");
    }
    harness.press(&["Return"]);
    harness.wait("both figures read again", &|| {
        [Side::Left, Side::Right]
            .iter()
            .all(|side| harness.window.panel(*side).space_info().contains("free"))
    });
    assert!(target.join("data").join("a.txt").exists());
}

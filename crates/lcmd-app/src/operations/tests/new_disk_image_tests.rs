//! GUI tests of "New disk image…". Ignored: each must run in its own process on
//! an isolated X11 display.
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
use libadwaita::prelude::{AdwApplicationWindowExt, AdwDialogExt};

use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: adw::Application,
    root: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(left.join("a.txt"), "a.txt").unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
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
        window.set_default_size(1000, 700);
        window.present();
        let harness = Self {
            window,
            _app: app,
            root,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| {
            !harness.window.panel(Side::Left).entries().is_empty()
                && harness.window.panel_fs_info(Side::Left).is_some()
        });
        harness.window.panel(Side::Left).focus_list();
        harness
    }

    fn left(&self) -> PathBuf {
        self.root.join("left")
    }

    fn right(&self) -> PathBuf {
        self.root.join("right")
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

    fn act(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    /// Real XTEST keys.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn open(&self) -> gtk::Entry {
        self.act("new-disk-image");
        self.wait("the dialog", &|| self.find("new-image-dialog").is_some());
        self.get("new-image-name")
    }

    fn create_button(&self) -> gtk::Button {
        self.get("new-image-create")
    }

    fn message(&self, name: &str) -> Option<String> {
        let label = self.get::<gtk::Label>(name);
        label.is_visible().then(|| label.text().to_string())
    }

    fn names(&self, side: Side) -> Vec<String> {
        let mut names: Vec<String> = self
            .window
            .panel(side)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn cursor(&self, side: Side) -> Option<String> {
        self.window
            .panel(side)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_new_image_is_opened_by_enter_and_copied_into_by_f5() {
    let h = Harness::new("newimage");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.panel(Side::Right).focus_list();
    let name = h.open();
    assert_eq!(name.text(), "floppy.img");
    // Typing replaces the name and keeps the extension.
    h.wait("the name's stem selected", &|| {
        name.selection_bounds() == Some((0, 6))
    });
    let sizes = h.get::<gtk::DropDown>("new-image-size");
    assert_eq!(sizes.selected(), 3, "1.44 MB");
    screenshot("new-image-light");
    h.press(&["d", "i", "s", "k"]);
    assert_eq!(name.text(), "disk.img");
    h.get::<gtk::Entry>("new-image-label").set_text("work disk");
    h.press(&["Return"]);
    let path = h.right().join("disk.img");
    h.wait("the image", &|| path.exists());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 1_474_560);
    assert_eq!(&std::fs::read(&path).unwrap()[43..54], b"WORK DISK  ");
    h.wait("dialog closed", &|| h.find("new-image-dialog").is_none());
    h.wait("cursor on the image", &|| {
        h.cursor(Side::Right).as_deref() == Some("disk.img")
    });

    h.press(&["Return"]);
    h.wait("the image opened", &|| {
        matches!(h.window.location(Side::Right), Location::Archive { .. })
            && h.window.panel_fs_info(Side::Right).is_some()
    });
    assert_eq!(h.names(Side::Right), [] as [String; 0]);

    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.panel(Side::Left).focus_list();
    h.press(&["F5"]);
    h.wait("the copy dialog", &|| h.window.visible_dialog().is_some());
    h.press(&["Return"]);
    h.wait("the file in the image", &|| {
        h.names(Side::Right) == ["a.txt"]
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_taken_name_and_a_bad_label_are_refused_while_typing() {
    let h = Harness::new("newimagerefused");
    std::fs::write(h.left().join("floppy.img"), "mine").unwrap();
    std::fs::write(h.left().join("floppy (2).img"), "mine").unwrap();
    h.window.dispatch(Msg::Refresh);
    h.wait("listed", &|| h.names(Side::Left).len() == 3);

    let name = h.open();
    // The first free name is proposed.
    assert_eq!(name.text(), "floppy (3).img");
    assert_eq!(h.message("new-image-name-error"), None);
    assert!(h.create_button().is_sensitive());
    screenshot("new-image-free-name");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(500));
    screenshot("new-image-free-name-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    // A typed name that is taken is still refused.
    name.set_text("floppy.img");
    assert!(
        h.message("new-image-name-error")
            .unwrap()
            .contains("floppy.img")
    );
    assert!(!h.create_button().is_sensitive());
    // So is the name the suffix is added to.
    name.set_text("floppy");
    assert!(!h.create_button().is_sensitive());
    name.set_text("x/y");
    assert!(h.message("new-image-name-error").is_some());
    name.set_text("other");
    assert_eq!(h.message("new-image-name-error"), None);
    assert!(h.create_button().is_sensitive());

    let label = h.get::<gtk::Entry>("new-image-label");
    label.set_text("a*b");
    assert!(h.message("new-image-label-error").unwrap().contains('*'));
    assert!(!h.create_button().is_sensitive());
    label.set_text("much too long");
    assert!(h.message("new-image-label-error").is_some());
    label.set_text("fine");
    assert_eq!(h.message("new-image-label-error"), None);
    assert!(h.create_button().is_sensitive());

    // A file that appears while the dialog is open is not written over.
    std::fs::write(h.left().join("other.img"), "theirs").unwrap();
    h.create_button().emit_clicked();
    h.wait("the refusal", &|| {
        h.message("new-image-name-error")
            .is_some_and(|message| message.contains("other.img"))
    });
    assert!(!h.create_button().is_sensitive());
    assert_eq!(
        std::fs::read(h.left().join("other.img")).unwrap(),
        b"theirs"
    );
    assert_eq!(std::fs::read(h.left().join("floppy.img")).unwrap(), b"mine");
    assert_eq!(std::fs::read_dir(h.left()).unwrap().count(), 4);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_dialog_fits_dark_and_narrow() {
    let h = Harness::new("newimagenarrow");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    let name = h.open();
    name.set_text("a");
    h.get::<gtk::Entry>("new-image-label").set_text("a*");
    screenshot("new-image-dark");
    h.window.visible_dialog().unwrap().close();
    crate::tests::test_input::resize_shown_window(&h.window, 360, 640);
    h.wait("narrow", &|| h.window.width() <= 360);
    let name = h.open();
    name.set_text("a");
    h.get::<gtk::Entry>("new-image-label").set_text("a*");
    screenshot("new-image-dark-360");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
    screenshot("new-image-light-360");
    h.wait("the button in the narrow window", &|| {
        h.create_button().is_mapped()
    });
}

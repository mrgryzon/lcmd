//! GUI tests of the name mask in the Copy dialog's target (`/backup/*.bak`).
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while !done() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    right: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let application = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 700);
        window.present();
        let harness = Self {
            window,
            root,
            right,
        };
        assert!(pump(PATIENCE_SECS, &|| {
            let state = harness.window.state_snapshot();
            let tab = state.panel(Side::Left).active_tab();
            matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
                && tab.listing.entries.len() == 2
        }));
        harness
    }

    /// Marks `names` of the left panel and opens the Copy dialog.
    fn open_copy(&self, names: &[&str]) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        let state = self.window.state_snapshot();
        for name in names {
            let key = state
                .panel(Side::Left)
                .active_tab()
                .listing
                .entries
                .iter()
                .find(|entry| entry.name.to_string_lossy() == *name)
                .map(|entry| entry.key())
                .unwrap();
            self.window.dispatch(Msg::ToggleMarkEntry(key));
        }
        pump(1, &|| false);
        gio::prelude::ActionGroupExt::activate_action(&self.window, "copy", None);
        assert!(pump(PATIENCE_SECS, &|| self
            .window
            .operations()
            .test_has_form()));
    }

    fn find(&self, name: &str) -> Option<gtk::Widget> {
        let form = self.window.operations().test_form()?;
        let mut stack = vec![form.child()?];
        while let Some(widget) = stack.pop() {
            if widget.widget_name() == name {
                return Some(widget);
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
        }
        None
    }

    fn button(&self, label: &str) -> gtk::Button {
        let form = self.window.operations().test_form().unwrap();
        let mut stack = vec![form.child().unwrap()];
        while let Some(widget) = stack.pop() {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && button.label().as_deref() == Some(label)
            {
                return button.clone();
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
        }
        panic!("no {label} button");
    }

    fn type_target(&self, text: &str) {
        self.find("transfer-target")
            .and_downcast::<gtk::Entry>()
            .unwrap()
            .set_text(text);
        pump(1, &|| false);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn copying_two_marked_files_with_a_mask_renames_them() {
    let harness = Harness::new("rename-mask-copy");
    harness.open_copy(&["a.txt", "b.txt"]);
    // The hint is there from the start.
    assert!(harness.find("transfer-target-hint").is_some());
    harness.type_target(&format!("{}/*.bak", harness.right.display()));
    assert!(harness.button("Copy").is_sensitive());
    assert!(!harness.find("transfer-target-error").unwrap().is_visible());
    harness.button("Copy").emit_clicked();
    let copied = pump(PATIENCE_SECS, &|| {
        harness.right.join("a.bak").exists() && harness.right.join("b.bak").exists()
    });
    assert!(
        copied,
        "right: {:?}, form open: {}",
        std::fs::read_dir(&harness.right)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>(),
        harness.window.operations().test_has_form()
    );
    assert!(pump(PATIENCE_SECS, &|| harness
        .window
        .operations()
        .test_jobs_idle()));
    assert_eq!(
        std::fs::read_to_string(harness.right.join("a.bak")).unwrap(),
        "a.txt"
    );
    assert!(!harness.right.join("a.txt").exists());
    assert!(harness.root.join("left/a.txt").exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_mask_with_a_missing_folder_disables_the_buttons() {
    let harness = Harness::new("rename-mask-missing");
    harness.open_copy(&["a.txt", "b.txt"]);
    harness.type_target(&format!("{}/nowhere/*.bak", harness.right.display()));
    assert!(!harness.button("Copy").is_sensitive());
    assert!(!harness.button("Queue (F2)").is_sensitive());
    let error = harness.find("transfer-target-error").unwrap();
    assert!(error.is_visible());
    assert!(
        error
            .downcast_ref::<gtk::Label>()
            .unwrap()
            .label()
            .contains("nowhere")
    );
    // Back to an existing folder: the error goes and the buttons work again.
    harness.type_target(&format!("{}/*.bak", harness.right.display()));
    assert!(harness.button("Copy").is_sensitive());
    assert!(!error.is_visible());
}

/// Several files, or one file sent to "name/", need a folder that is there: the
/// dialog stays open and says which one is missing.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_missing_target_folder_is_named_in_the_dialog() {
    let harness = Harness::new("target-missing");
    let refused = |names: &[&str], typed: &str| {
        harness.open_copy(names);
        harness.type_target(&format!("{}/{typed}", harness.right.display()));
        harness.button("Copy").emit_clicked();
        let error = harness
            .find("transfer-target-error")
            .and_downcast::<gtk::Label>()
            .unwrap();
        assert!(pump(PATIENCE_SECS, &|| error.is_visible()), "{typed}");
        assert!(error.label().contains("nowhere does not exist"), "{typed}");
        assert!(!harness.right.join("nowhere").exists(), "{typed}");
        // Another target takes the reason away again.
        harness.type_target(&harness.right.display().to_string());
        assert!(!error.is_visible());
        assert!(harness.button("Copy").is_sensitive());
        harness.window.operations().test_form().unwrap().close();
        pump(1, &|| false);
        harness.window.dispatch(Msg::ClearMarks);
    };
    refused(&["a.txt", "b.txt"], "nowhere");
    refused(&["a.txt"], "nowhere/");
}

fn screenshot(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    pump(1, &|| false);
    let status = std::process::Command::new("import")
        .arg("-display")
        .arg(display)
        .args(["-window", "root"])
        .arg(std::path::Path::new(&dir).join(name))
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// With `LCMD_SHOT_DIR` set, saves the dialog with the hint and with the error,
/// in both colour schemes.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn rename_mask_screenshots() {
    let harness = Harness::new("rename-mask-shots");
    harness.open_copy(&["a.txt", "b.txt"]);
    for (scheme, name) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        harness.type_target(&format!("{}/*.bak", harness.right.display()));
        screenshot(&format!("copy-mask-hint-{name}.png"));
        harness.type_target("/no/such/folder/*.bak");
        screenshot(&format!("copy-mask-error-{name}.png"));
    }
}

//! GUI tests of "Copy what symbolic links point to" in the Copy dialog and its
//! default from Preferences (`file_ops.follow_symlinks`).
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
        std::os::unix::fs::symlink("a.txt", left.join("link")).unwrap();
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
                && tab.listing.entries.len() == 3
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

    fn follow_check(&self) -> gtk::CheckButton {
        self.find("transfer-follow-symlinks")
            .and_downcast::<gtk::CheckButton>()
            .expect("the check box")
    }

    /// Clicks Copy and waits until the job has finished.
    fn copy_now(&self) {
        self.button("Copy").emit_clicked();
        assert!(pump(PATIENCE_SECS, &|| self
            .window
            .operations()
            .test_jobs_idle()));
        assert!(pump(PATIENCE_SECS, &|| !self
            .window
            .operations()
            .test_has_form()));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_check_box_is_in_the_options_group_and_off_by_default() {
    let harness = Harness::new("follow-links-default");
    harness.open_copy(&["link"]);
    let check = harness.follow_check();
    assert_eq!(
        check.label().as_deref(),
        Some("Copy what symbolic links point to")
    );
    assert!(!check.is_active(), "links stay links by default");
    // The options share one group, which can take more check boxes later.
    let group = harness.find("transfer-options").unwrap();
    assert_eq!(check.parent().as_ref(), Some(&group));
    let mut labels = Vec::new();
    let mut child = group.first_child();
    while let Some(widget) = child {
        if let Some(button) = widget.downcast_ref::<gtk::CheckButton>() {
            labels.push(button.label().unwrap().to_string());
        }
        child = widget.next_sibling();
    }
    assert_eq!(
        labels,
        [
            "Preserve permissions & times",
            "Verify after copy",
            "Copy what symbolic links point to"
        ]
    );
    harness.copy_now();
    let copied = harness.right.join("link");
    assert!(
        std::fs::symlink_metadata(&copied)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_link(&copied).unwrap(),
        std::path::Path::new("a.txt")
    );
    assert_eq!(
        harness.window.operations().test_last_follow_symlinks(),
        Some(false)
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ticking_the_box_copies_what_the_link_points_to_for_that_copy_only() {
    let harness = Harness::new("follow-links-tick");
    harness.open_copy(&["link"]);
    harness.follow_check().set_active(true);
    harness.copy_now();
    let copied = harness.right.join("link");
    let metadata = std::fs::symlink_metadata(&copied).unwrap();
    assert!(metadata.is_file() && !metadata.file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&copied).unwrap(), "a.txt");
    assert_eq!(
        harness.window.operations().test_last_follow_symlinks(),
        Some(true)
    );
    // Only that copy: the setting is unchanged and the next dialog is clear.
    assert!(!harness.window.config_snapshot().file_ops.follow_symlinks);
    harness.open_copy(&["b.txt"]);
    assert!(!harness.follow_check().is_active());
    harness.window.operations().close_form_for_test();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_preferences_setting_is_the_initial_state_of_the_box() {
    let harness = Harness::new("follow-links-setting");
    harness
        .window
        .save_config_setting("file_ops.follow_symlinks", &true)
        .unwrap();
    harness.open_copy(&["link"]);
    assert!(
        harness.follow_check().is_active(),
        "setting on checks the box"
    );
    // Unticking it makes this copy keep the link; the setting stays on.
    harness.follow_check().set_active(false);
    harness.copy_now();
    assert!(
        std::fs::symlink_metadata(harness.right.join("link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        harness.window.operations().test_last_follow_symlinks(),
        Some(false)
    );
    assert!(harness.window.config_snapshot().file_ops.follow_symlinks);
    std::fs::remove_file(harness.right.join("link")).unwrap();
    harness.open_copy(&["link"]);
    assert!(
        harness.follow_check().is_active(),
        "still seeded from the setting"
    );
    harness.copy_now();
    let metadata = std::fs::symlink_metadata(harness.right.join("link")).unwrap();
    assert!(metadata.is_file());
    assert_eq!(
        harness.window.operations().test_last_follow_symlinks(),
        Some(true)
    );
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

/// With `LCMD_SHOT_DIR` set, saves the Copy dialog in both colour schemes.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn copy_dialog_screenshots() {
    let harness = Harness::new("follow-links-shots");
    harness.open_copy(&["a.txt", "link"]);
    for (scheme, name) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        screenshot(&format!("copy-links-{name}.png"));
    }
}

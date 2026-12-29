//! GUI test of deleting a folder that holds read-only folders: Delete permanently
//! asks "Delete read-only folders?" once, and "Delete" removes the folder. Tests run
//! as a normal user (root would bypass the permissions).
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn make_writable(path: &Path) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if metadata.is_dir() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            make_writable(&entry.path());
        }
    }
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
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
        // A Go module cache: read-only folders all the way down.
        let module = left.join("gomodcache/example.com/mod@v1.0.0");
        std::fs::create_dir_all(module.join("internal")).unwrap();
        std::fs::write(module.join("go.mod"), "module example.com/mod\n").unwrap();
        std::fs::write(module.join("internal/x.go"), "package internal\n").unwrap();
        std::fs::create_dir_all(&right).unwrap();
        chmod(&module.join("internal"), 0o555);
        chmod(&module, 0o555);
        chmod(&left.join("gomodcache/example.com"), 0o555);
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
        let harness = Self { window, root, left };
        assert!(harness.wait(&|| harness.listed(&["gomodcache"])));
        harness
    }

    #[allow(clippy::unused_self)]
    fn wait(&self, done: &dyn Fn() -> bool) -> bool {
        pump(PATIENCE_SECS, done)
    }

    fn listed(&self, expected: &[&str]) -> bool {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        if !matches!(tab.load, lcmd_core::LoadState::Loaded { .. }) {
            return false;
        }
        let mut names: Vec<_> = tab
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names == expected
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn jobs_idle(&self) -> bool {
        self.window.operations().test_jobs_idle()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        make_writable(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn check_button(root: &gtk::Widget) -> Option<gtk::CheckButton> {
    if let Some(button) = root.downcast_ref::<gtk::CheckButton>() {
        return Some(button.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = check_button(&current) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn deleting_a_folder_with_read_only_folders_asks_once_and_deletes_it() {
    assert_ne!(
        std::env::var("USER").as_deref().ok(),
        Some("root"),
        "run as a normal user"
    );
    let h = Harness::new("deletereadonly");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("mark-all");
    h.activate("delete-permanent");
    assert!(h.wait(&|| h.window.operations().test_alert().is_some()));
    let alert = h.window.operations().test_alert().unwrap();
    alert.emit_by_name::<()>("response", &[&"delete"]);
    alert.close();

    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    assert_eq!(
        question.heading().as_deref(),
        Some("Delete read-only folders?")
    );
    assert_eq!(
        question.body().as_str(),
        "“gomodcache” contains read-only folders. Delete them anyway?"
    );
    for response in ["abort", "skip", "delete"] {
        assert!(question.has_response(response), "{response}");
    }
    assert_eq!(question.default_response().as_deref(), Some("skip"));
    assert_eq!(
        question.response_appearance("delete"),
        adw::ResponseAppearance::Destructive
    );
    let apply = check_button(&question.extra_child().expect("extra child")).expect("checkbox");
    assert_eq!(apply.label().as_deref(), Some("Apply to all"));
    assert!(apply.is_focusable(), "reachable with Tab");
    // Nothing is removed while the question is open.
    assert!(
        h.left
            .join("gomodcache/example.com/mod@v1.0.0/go.mod")
            .exists()
    );

    if let Some(dir) = std::env::var_os("LCMD_SHOTS_DIR").map(PathBuf::from) {
        for (name, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            pump(1, &|| false);
            crate::devtools::window_texture(&h.window)
                .expect("window texture")
                .save_to_png(dir.join(format!("delete-read-only-{name}.png")))
                .expect("save");
        }
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    }

    question.emit_by_name::<()>("response", &[&"delete"]);
    question.close();

    assert!(h.wait(&|| h.jobs_idle() && !h.left.join("gomodcache").exists()));
    assert!(
        h.window
            .operations()
            .test_question()
            .is_none_or(|other| other == question),
        "asked once"
    );
    assert!(h.wait(&|| h.listed(&[])));
}

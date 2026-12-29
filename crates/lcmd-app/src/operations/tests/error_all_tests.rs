//! GUI test of "Apply to all errors" in the error question of a job: deleting three
//! files in a read-only folder asks once, "Skip" with the checkbox skips the rest.
//! Tests run as a normal user (root would bypass the permission).
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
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
    locked: PathBuf,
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
        let locked = root.join("locked");
        let right = root.join("right");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(locked.join(name), name).unwrap();
        }
        // Names cannot be removed from a folder without write permission.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            AppState::new(Location::local(&locked), Location::local(&right)),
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
            locked,
        };
        assert!(harness.wait(&|| harness.listed(&["a.txt", "b.txt", "c.txt"])));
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
        let _ = std::fs::set_permissions(&self.locked, std::fs::Permissions::from_mode(0o755));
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
fn skip_with_apply_to_all_errors_skips_the_remaining_errors_without_asking() {
    assert_ne!(
        std::env::var("USER").as_deref().ok(),
        Some("root"),
        "run as a normal user"
    );
    let h = Harness::new("errorallskip");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("mark-all");
    h.activate("delete-permanent");
    assert!(h.wait(&|| h.window.operations().test_alert().is_some()));
    let alert = h.window.operations().test_alert().unwrap();
    alert.emit_by_name::<()>("response", &[&"delete"]);
    alert.close();

    // The first failing file asks, with the checkbox next to Skip and Retry.
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    assert_eq!(question.heading().as_deref(), Some("Operation error"));
    assert!(question.has_response("skip") && question.has_response("retry"));
    assert_eq!(question.default_response().as_deref(), Some("retry"));
    let apply = check_button(&question.extra_child().expect("extra child")).expect("checkbox");
    assert_eq!(
        apply.label().as_deref(),
        Some("Apply to all errors of this kind")
    );
    assert!(!apply.is_active());
    assert!(apply.is_focusable(), "reachable with Tab");
    apply.set_active(true);
    question.emit_by_name::<()>("response", &[&"skip"]);
    question.close();

    // The other two failures are skipped without a dialog.
    let asked_again = std::cell::Cell::new(false);
    assert!(h.wait(&|| {
        if h.window
            .operations()
            .test_question()
            .is_some_and(|other| other != question)
        {
            asked_again.set(true);
        }
        h.jobs_idle()
    }));
    assert!(!asked_again.get(), "no more questions");
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert!(h.locked.join(name).exists(), "{name} is still there");
    }
}

/// The trash asks nothing about an item it cannot take: the end message says why
/// in plain words, with the system's text under "Details".
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_failure_without_a_question_is_said_in_plain_words() {
    let h = Harness::new("errorsentence");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("mark-all");
    h.activate("delete");
    assert!(h.wait(&|| h.window.operations().test_alert().is_some()));
    let alert = h.window.operations().test_alert().unwrap();
    alert.emit_by_name::<()>("response", &[&"trash"]);
    alert.close();
    let told = || {
        labels(h.window.upcast_ref())
            .into_iter()
            .find(|text| text.contains("incomplete"))
    };
    assert!(h.wait(&|| told().is_some()));
    let told = told().unwrap();
    assert!(
        told.contains("You do not have permission to do this (a.txt)"),
        "{told}"
    );
    assert!(h.window.operations().test_question().is_none());
    let operations = h.window.operations();
    let list = operations.problems.borrow().back().unwrap().list(10);
    assert!(
        list.contains("You do not have permission to do this.\n"),
        "{list}"
    );
    assert!(list.to_lowercase().contains("permission denied"), "{list}");
}

fn labels(widget: &gtk::Widget) -> Vec<String> {
    let mut found: Vec<String> = widget
        .downcast_ref::<gtk::Label>()
        .map(|label| label.text().to_string())
        .into_iter()
        .collect();
    let mut child = widget.first_child();
    while let Some(current) = child {
        found.extend(labels(&current));
        child = current.next_sibling();
    }
    found
}

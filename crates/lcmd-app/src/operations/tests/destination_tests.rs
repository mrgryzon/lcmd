//! GUI tests of the dialogs whose destination is slow to answer (a share of a
//! computer that is off, a hanging mount): the lookup is held back, and the
//! window goes on answering, Escape cancels and one job starts.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::operations::destination::HOLD;
use crate::window::{LcmdWindow, WindowOptions};

fn pump(seconds: f64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while !done() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

fn settle() {
    pump(0.6, &|| false);
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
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
            left,
            right,
        };
        assert!(pump(PATIENCE.as_secs_f64(), &|| {
            let state = harness.window.state_snapshot();
            state.panel(Side::Left).active_tab().listing.entries.len() == 2
        }));
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
        harness
    }

    fn mark(&self, names: &[&str]) {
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
        settle();
    }

    fn open(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
        assert!(pump(PATIENCE.as_secs_f64(), &|| self
            .window
            .operations()
            .test_has_form()));
        settle();
    }

    fn widgets(&self) -> Vec<gtk::Widget> {
        let mut found = Vec::new();
        let mut stack: Vec<gtk::Widget> = self
            .window
            .operations()
            .test_form()
            .and_then(|form| form.child())
            .into_iter()
            .collect();
        while let Some(widget) = stack.pop() {
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
            found.push(widget);
        }
        found
    }

    fn entry(&self, name: &str) -> gtk::Entry {
        self.widgets()
            .into_iter()
            .find(|widget| widget.widget_name() == name)
            .and_downcast()
            .unwrap_or_else(|| panic!("no entry {name}"))
    }

    fn button(&self, label: &str) -> gtk::Button {
        self.widgets()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("no {label} button"))
    }

    fn jobs(&self) -> usize {
        self.window.operations().test_job_ids().len()
    }

    fn form_open(&self) -> bool {
        self.window.operations().test_has_form()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        HOLD.store(false, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn press_escape() {
    let status = crate::tests::test_input::command("send_keys")
        .args(["Escape"])
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_slow_destination_is_waited_for_and_one_job_starts() {
    let harness = Harness::new("destination-slow-copy");
    harness.mark(&["a.txt", "b.txt"]);
    harness.open("copy");
    harness.window.operations().test_hold_jobs();
    HOLD.store(true, Ordering::Relaxed);
    let (copy, queue) = (harness.button("Copy"), harness.button("Queue (F2)"));
    let started = Instant::now();
    copy.emit_clicked();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!copy.is_sensitive() && !queue.is_sensitive());
    // The main loop goes on.
    let ticked = Rc::new(Cell::new(false));
    let tick = Rc::clone(&ticked);
    glib::timeout_add_local_once(Duration::from_millis(50), move || tick.set(true));
    assert!(pump(PATIENCE.as_secs_f64(), &|| ticked.get()));
    // Confirming again, however it is done, starts nothing more.
    copy.emit_clicked();
    queue.emit_clicked();
    settle();
    assert!(harness.form_open());
    assert_eq!(harness.jobs(), 0);

    HOLD.store(false, Ordering::Relaxed);
    assert!(pump(PATIENCE.as_secs_f64(), &|| !harness.form_open()));
    settle();
    assert_eq!(harness.jobs(), 1);
    harness.window.operations().test_release_jobs();
    assert!(pump(PATIENCE.as_secs_f64(), &|| harness
        .window
        .operations()
        .test_jobs_idle()));
    assert!(harness.right.join("a.txt").exists() && harness.right.join("b.txt").exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn escape_while_the_destination_is_waited_for_starts_nothing() {
    let harness = Harness::new("destination-slow-escape");
    harness.open("move");
    HOLD.store(true, Ordering::Relaxed);
    harness.button("Move").emit_clicked();
    assert!(harness.form_open());
    press_escape();
    assert!(pump(PATIENCE.as_secs_f64(), &|| !harness.form_open()));
    HOLD.store(false, Ordering::Relaxed);
    settle();
    assert_eq!(harness.jobs(), 0);
    assert!(harness.left.join("a.txt").exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn editing_the_destination_gives_up_the_wait() {
    let harness = Harness::new("destination-slow-edit");
    harness.open("copy");
    HOLD.store(true, Ordering::Relaxed);
    let copy = harness.button("Copy");
    copy.emit_clicked();
    assert!(!copy.is_sensitive());
    harness
        .entry("transfer-target")
        .set_text(&harness.root.to_string_lossy());
    assert!(copy.is_sensitive());
    HOLD.store(false, Ordering::Relaxed);
    settle();
    assert!(harness.form_open());
    assert_eq!(harness.jobs(), 0);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_slow_mask_folder_that_is_missing_is_reported_when_known() {
    let harness = Harness::new("destination-slow-mask");
    harness.mark(&["a.txt", "b.txt"]);
    harness.open("copy");
    HOLD.store(true, Ordering::Relaxed);
    harness
        .entry("transfer-target")
        .set_text(&format!("{}/nowhere/*.bak", harness.right.display()));
    let copy = harness.button("Copy");
    // Not known yet: nothing is claimed.
    assert!(copy.is_sensitive());
    HOLD.store(false, Ordering::Relaxed);
    assert!(pump(PATIENCE.as_secs_f64(), &|| !copy.is_sensitive()));
    assert!(
        harness.widgets().iter().any(|widget| {
            widget.widget_name() == "transfer-target-error" && widget.is_visible()
        })
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn packing_to_a_slow_folder_waits_and_packs_once() {
    let harness = Harness::new("destination-slow-pack");
    harness.open("pack");
    let archive = harness.right.join("made.zip");
    harness
        .entry("pack-path")
        .set_text(&archive.to_string_lossy());
    HOLD.store(true, Ordering::Relaxed);
    let submit: gtk::Button = harness
        .widgets()
        .into_iter()
        .find(|widget| widget.widget_name() == "pack-submit")
        .and_downcast()
        .unwrap();
    submit.emit_clicked();
    submit.emit_clicked();
    settle();
    assert!(harness.form_open() && !submit.is_sensitive());
    assert_eq!(harness.jobs(), 0);
    harness.window.operations().test_hold_jobs();
    HOLD.store(false, Ordering::Relaxed);
    assert!(pump(PATIENCE.as_secs_f64(), &|| !harness.form_open()));
    assert_eq!(harness.jobs(), 1);
    harness.window.operations().test_release_jobs();
    assert!(pump(PATIENCE.as_secs_f64(), &|| archive.exists()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn unpacking_to_a_slow_folder_waits_and_unpacks_once() {
    let harness = Harness::new("destination-slow-unpack");
    crate::tests::test_input::write_zip(&harness.left.join("c.zip"), &[("in.txt", "x")]);
    assert!(pump(PATIENCE.as_secs_f64(), &|| {
        let state = harness.window.state_snapshot();
        state.panel(Side::Left).active_tab().listing.entries.len() == 3
    }));
    harness.mark(&["c.zip"]);
    harness.open("unpack");
    HOLD.store(true, Ordering::Relaxed);
    let check: gtk::CheckButton = harness
        .widgets()
        .into_iter()
        .find(|widget| widget.widget_name() == "unpack-own-folder")
        .and_downcast()
        .unwrap();
    check.set_active(true);
    let submit = harness.button("Unpack");
    submit.emit_clicked();
    submit.emit_clicked();
    settle();
    assert!(harness.form_open() && !submit.is_sensitive());
    assert_eq!(harness.jobs(), 0);
    harness.window.operations().test_hold_jobs();
    HOLD.store(false, Ordering::Relaxed);
    assert!(pump(PATIENCE.as_secs_f64(), &|| !harness.form_open()));
    assert_eq!(harness.jobs(), 1);
    harness.window.operations().test_release_jobs();
    assert!(pump(PATIENCE.as_secs_f64(), &|| harness
        .right
        .join("c/in.txt")
        .exists()));
}

/// Splitting and encoding look whether the typed folder is there.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_slow_folder_for_parts_is_waited_for_and_one_job_starts() {
    let harness = Harness::new("destination-slow-split");
    harness.mark(&["a.txt"]);
    for (action, folder, button) in [
        ("split", "split-folder", "Split"),
        ("encode", "encode-folder", "Encode"),
    ] {
        harness.open(action);
        let jobs = harness.jobs();
        harness.window.operations().test_hold_jobs();
        harness
            .entry(folder)
            .set_text(&harness.right.to_string_lossy());
        HOLD.store(true, Ordering::Relaxed);
        let submit = harness.button(button);
        submit.emit_clicked();
        submit.emit_clicked();
        settle();
        assert!(harness.form_open() && !submit.is_sensitive(), "{action}");
        assert_eq!(harness.jobs(), jobs, "{action}");
        HOLD.store(false, Ordering::Relaxed);
        assert!(
            pump(PATIENCE.as_secs_f64(), &|| !harness.form_open()),
            "{action}"
        );
        assert_eq!(harness.jobs(), jobs + 1, "{action}");
        harness.window.operations().test_release_jobs();
        assert!(pump(PATIENCE.as_secs_f64(), &|| harness
            .window
            .operations()
            .test_jobs_idle()));
    }
}

/// Pasting and dropping into a ZIP first read whether it can be changed.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn pasting_into_a_slow_archive_waits_and_adds_once() {
    let harness = Harness::new("destination-slow-archive");
    let archive = harness.right.join("c.zip");
    crate::tests::test_input::write_zip(&archive, &[("in.txt", "x")]);
    let inside = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    };
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Navigate(inside.clone()));
    assert!(pump(PATIENCE.as_secs_f64(), &|| {
        harness.window.location(Side::Right) == inside
            && harness.window.panel_fs_info(Side::Right).is_some()
    }));
    settle();
    let paste = || {
        harness.window.operations().transfer_locations(
            vec![Location::local(harness.left.join("a.txt"))],
            inside.clone(),
            false,
            Side::Right,
        );
    };
    harness.window.operations().test_hold_jobs();
    HOLD.store(true, Ordering::Relaxed);
    paste();
    paste();
    settle();
    assert_eq!(harness.jobs(), 0);
    HOLD.store(false, Ordering::Relaxed);
    assert!(pump(PATIENCE.as_secs_f64(), &|| harness.jobs() > 0));
    settle();
    assert_eq!(harness.jobs(), 1);
    harness.window.operations().test_release_jobs();
}

/// With a real share of a computer that is not there (an address reserved for
/// documentation): Windows takes some 20 seconds to say so.
#[cfg(windows)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_share_of_a_computer_that_is_off_does_not_freeze_the_window() {
    let harness = Harness::new("destination-off-host");
    harness.mark(&["a.txt"]);
    harness.open("copy");
    harness
        .entry("transfer-target")
        .set_text(r"\\192.0.2.1\share\x");
    let copy = harness.button("Copy");
    let started = Instant::now();
    copy.emit_clicked();
    let held = started.elapsed();
    assert!(held < Duration::from_secs(2), "the click took {held:?}");
    assert!(harness.form_open() && !copy.is_sensitive());
    // Until the answer, and past the job it starts, the main loop goes on.
    let (mut last, mut longest) = (Instant::now(), Duration::ZERO);
    let mut answered = None;
    while started.elapsed() < Duration::from_secs(90) {
        pump(0.05, &|| false);
        longest = longest.max(last.elapsed());
        last = Instant::now();
        if !harness.form_open() {
            let at = *answered.get_or_insert_with(Instant::now);
            if at.elapsed() > Duration::from_secs(5) {
                break;
            }
        }
    }
    eprintln!(
        "answered after {:?}, longest pause {longest:?}",
        answered.map(|at| at - started)
    );
    assert!(answered.is_some(), "no answer");
    assert!(longest < Duration::from_secs(2), "frozen for {longest:?}");
}

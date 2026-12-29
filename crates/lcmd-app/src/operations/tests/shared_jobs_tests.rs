//! GUI tests of the application-wide job queue with two main windows: a job
//! reports to the window it was started from (its question opens over that
//! window, or over the remaining one when it was closed), every window's job
//! list shows the jobs of all windows, and a changed setting reaches both.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::operations::QuestionDialog;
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

/// Two main windows of one application, `a` and `b`, each with its own folders.
struct Harness {
    a: LcmdWindow,
    b: LcmdWindow,
    root: PathBuf,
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
        for folder in ["a/left", "a/right", "b/left", "b/right"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        // A file that exists on both sides of window b: copying it asks.
        std::fs::write(root.join("b/left/clash.txt"), b"new").unwrap();
        std::fs::write(root.join("b/right/clash.txt"), b"old").unwrap();
        std::fs::write(root.join("a/left/one.txt"), b"one").unwrap();
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let store = Rc::new(RefCell::new(Some(store)));
        let window = |name: &str| {
            let window = LcmdWindow::new(
                &application,
                AppState::new(
                    Location::local(root.join(name).join("left")),
                    Location::local(root.join(name).join("right")),
                ),
                WindowOptions {
                    show_parent: false,
                    parallelism: 2,
                    config: config.clone(),
                    config_store: store.clone(),
                },
            );
            window.set_default_size(1000, 700);
            window.present();
            window
        };
        let a = window("a");
        let b = window("b");
        Self { a, b, root }
    }

    #[allow(clippy::unused_self)]
    fn wait(&self, done: &dyn Fn() -> bool) -> bool {
        pump(PATIENCE_SECS, done)
    }

    /// Selects `name` in the left panel of `window` and waits until it is listed.
    fn select(&self, window: &LcmdWindow, name: &str) {
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        let selection = window.panel(Side::Left).selection();
        let index_of = || {
            (0..selection.n_items()).find(|index| {
                selection
                    .item(*index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name.to_string_lossy() == name)
            })
        };
        assert!(self.wait(&|| index_of().is_some()), "{name} is not listed");
        selection.set_selected(index_of().unwrap());
        window.panel(Side::Left).focus_list();
        pump(1, &|| false);
    }

    /// F5 on `name` in `window`, confirming the dialog.
    fn copy(&self, window: &LcmdWindow, name: &str) {
        self.select(window, name);
        gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
        assert!(self.wait(&|| window.operations().test_has_form()));
        window.operations().test_submit_form("Copy");
    }

    /// The window a question is open over.
    fn over(question: &QuestionDialog) -> Option<LcmdWindow> {
        question.root().and_downcast::<LcmdWindow>()
    }

    fn rows(window: &LcmdWindow) -> usize {
        let list = window.operation_widgets().3;
        let mut count = 0;
        let mut child = list.first_child();
        while let Some(widget) = child {
            count += 1;
            child = widget.next_sibling();
        }
        count
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.a.close();
        self.b.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_question_of_a_job_started_in_window_b_opens_over_b() {
    let h = Harness::new("jobs-question-b");
    h.copy(&h.b, "clash.txt");
    assert!(h.wait(&|| h.b.operations().test_question().is_some()));
    let question = h.b.operations().test_question().unwrap();
    assert_eq!(Harness::over(&question).as_ref(), Some(&h.b));
    // The same queue: window a sees the job, and no question is open over it.
    assert_eq!(
        h.a.operations().test_job_ids(),
        h.b.operations().test_job_ids()
    );
    assert_eq!(h.a.operations().test_job_ids().len(), 1);
    question.respond("skip");
    assert!(h.wait(&|| h.a.operations().test_jobs_idle()));
    // Skipped: the old file stays.
    assert_eq!(
        std::fs::read(h.root.join("b/right/clash.txt")).unwrap(),
        b"old"
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_job_list_of_every_window_shows_the_jobs_of_all_windows() {
    let h = Harness::new("jobs-list");
    h.a.operations().test_hold_jobs();
    h.b.operations().test_hold_jobs();
    h.copy(&h.a, "one.txt");
    h.copy(&h.b, "clash.txt");
    assert!(h.wait(&|| h.a.operations().test_job_ids().len() == 2));
    assert_eq!(h.b.operations().test_job_ids().len(), 2);
    for window in [&h.a, &h.b] {
        assert!(h.wait(&|| Harness::rows(window) == 2), "rows of {window:?}");
        assert!(window.operation_widgets().1.is_visible());
        assert_eq!(window.operation_widgets().2.label(), "2");
    }
    h.a.operations().test_release_jobs();
    h.b.operations().test_release_jobs();
    // The job of b asks about the clash; skip it.
    assert!(h.wait(&|| h.b.operations().test_question().is_some()));
    h.b.operations().test_question().unwrap().respond("skip");
    assert!(h.wait(&|| h.a.operations().test_jobs_idle()));
    assert!(h.wait(&|| Harness::rows(&h.a) == 0 && Harness::rows(&h.b) == 0));
    assert!(h.root.join("a/right/one.txt").is_file());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn after_the_window_that_started_a_job_is_closed_its_question_opens_over_the_other() {
    let h = Harness::new("jobs-closed");
    let operations_b = h.b.operations().clone();
    operations_b.test_hold_jobs();
    h.copy(&h.b, "clash.txt");
    assert!(h.wait(&|| !operations_b.test_jobs_idle()));
    h.b.close();
    pump(1, &|| false);
    // The job outlives its window and is still in the queue.
    assert_eq!(h.a.operations().test_job_ids().len(), 1);
    operations_b.test_release_jobs();
    assert!(h.wait(&|| h.a.operations().test_question().is_some()));
    let question = h.a.operations().test_question().unwrap();
    assert_eq!(Harness::over(&question).as_ref(), Some(&h.a));
    assert_eq!(Harness::over(&question).as_ref(), Some(&h.a));
    question.respond("overwrite");
    assert!(h.wait(&|| h.a.operations().test_jobs_idle()));
    assert_eq!(
        std::fs::read(h.root.join("b/right/clash.txt")).unwrap(),
        b"new"
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_question_that_moves_to_the_other_window_keeps_the_chosen_action() {
    let h = Harness::new("jobs-moved-choice");
    h.copy(&h.b, "clash.txt");
    assert!(h.wait(&|| h.b.operations().test_question().is_some()));
    let question = h.b.operations().test_question().unwrap();
    crate::operations::conflict_choice::choose(&question, "rename_existing");
    drop(question);
    h.b.close();
    assert!(h.wait(&|| {
        h.a.operations()
            .test_question()
            .is_some_and(|question| Harness::over(&question).as_ref() == Some(&h.a))
    }));
    let question = h.a.operations().test_question().unwrap();
    assert!(question.has_response("rename_existing"));
    question.respond("rename_existing");
    assert!(h.wait(&|| h.a.operations().test_jobs_idle()));
    assert_eq!(
        std::fs::read(h.root.join("b/right/clash (2).txt")).unwrap(),
        b"old"
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_changed_setting_applies_to_both_windows() {
    let h = Harness::new("jobs-settings");
    let state = |window: &LcmdWindow| {
        window
            .lookup_action("show-toolbar")
            .and_then(|action| action.state())
            .and_then(|state| state.get::<bool>())
    };
    assert_eq!(state(&h.a), Some(true));
    assert_eq!(state(&h.b), Some(true));
    h.a.save_config_setting("appearance.show_toolbar", &false)
        .unwrap();
    assert_eq!(state(&h.a), Some(false));
    assert_eq!(state(&h.b), Some(false));
    // The queue's parallelism is shared, too.
    h.b.save_config_setting("file_ops.max_parallel_jobs", &3_u32)
        .unwrap();
    assert_eq!(h.a.operations().test_parallelism(), 3);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_question_open_over_a_closing_window_moves_to_the_other_and_the_job_goes_on() {
    let h = Harness::new("jobs-open-question");
    h.copy(&h.b, "clash.txt");
    assert!(h.wait(&|| h.b.operations().test_question().is_some()));
    let first = h.b.operations().test_question().unwrap();
    assert_eq!(Harness::over(&first).as_ref(), Some(&h.b));
    h.b.close();
    // The same question, shown again over the remaining window.
    assert!(h.wait(&|| {
        h.a.operations()
            .test_question()
            .is_some_and(|question| Harness::over(&question).as_ref() == Some(&h.a))
    }));
    // The job still waits: nothing was copied or cancelled.
    assert_eq!(h.a.operations().test_job_ids().len(), 1);
    assert_eq!(
        std::fs::read(h.root.join("b/right/clash.txt")).unwrap(),
        b"old"
    );
    h.a.operations()
        .test_question()
        .unwrap()
        .respond("overwrite");
    assert!(h.wait(&|| h.a.operations().test_jobs_idle()));
    assert_eq!(
        std::fs::read(h.root.join("b/right/clash.txt")).unwrap(),
        b"new"
    );
}

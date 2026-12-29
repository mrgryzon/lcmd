//! GUI tests of the Quit command: saving all windows for the next start, and
//! the question when jobs would be cancelled.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{ConfigStore, Location, Msg, SessionStore, Side};
use libadwaita as adw;

use crate::application::{self, AppOptions};
use crate::window::{LcmdWindow, session_windows};

pub(super) fn pump(done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !done() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

pub(crate) fn act(window: &LcmdWindow, action: &str) {
    gio::prelude::ActionGroupExt::activate_action(window, action, None);
}

/// A fresh folder with `config`, `one`, `two` and `three`.
pub(crate) fn folders(id: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
    for folder in ["config", "one", "two", "three"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    // Settings of an earlier use, so that these starts show no quick tour.
    ConfigStore::open(Some(&root.join("config"))).unwrap();
    root
}

fn set_restore_all(root: &Path, on: bool) {
    let mut store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    store.config_mut().general.restore_all_windows = on;
    store.save().unwrap();
}

/// One start of lcmd with the configuration in `root`, from start to end:
/// `drive` is called again and again with the open windows until it returns
/// true, and has to end the application itself.
pub(crate) fn start(root: &Path, mut drive: impl FnMut(&[LcmdWindow]) -> bool + 'static) {
    let done = Rc::new(Cell::new(false));
    let timed_out = Rc::new(Cell::new(false));
    let began = Instant::now();
    glib::timeout_add_local(Duration::from_millis(200), {
        let done = done.clone();
        let timed_out = timed_out.clone();
        move || {
            let windows = session_windows::open_windows();
            if began.elapsed() > PATIENCE {
                timed_out.set(true);
                for window in windows {
                    window.close();
                }
                return glib::ControlFlow::Break;
            }
            if !windows.is_empty() && !windows.iter().any(LcmdWindow::is_loading) && drive(&windows)
            {
                done.set(true);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        }
    });
    application::run(AppOptions {
        self_test: false,
        screenshot: None,
        config_dir: Some(root.join("config")),
        initial: crate::launch::open::Initial::default(),
        scenario: None,
        diagnostics: false,
        no_native_input: false,
    });
    // A second start in this process must not find the windows of the first.
    for window in session_windows::open_windows() {
        window.destroy();
    }
    assert!(!timed_out.get(), "the start did not finish");
    assert!(done.get(), "the application ended early");
}

/// Makes the left panel of each window show one folder of `root`.
pub(super) fn show(windows: &[LcmdWindow], root: &Path, names: &[&str]) {
    for (window, name) in windows.iter().zip(names) {
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window.dispatch(Msg::OpenTabAt(Location::local(root.join(name))));
    }
}

/// The folders (by name) the left panels of the saved windows show.
pub(super) fn saved_folders(root: &Path) -> Vec<String> {
    let store = SessionStore::open(Some(&root.join("config"))).unwrap();
    let mut names: Vec<String> = store
        .session()
        .windows
        .iter()
        .map(|window| {
            let panel = &window.panels[0];
            let path = panel.tabs[panel.active_tab].location.path.as_ref();
            path.and_then(|path| path.file_name())
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// Waits for `windows` main windows and returns the folders they show.
fn restored(root: &Path, count: usize) -> Vec<PathBuf> {
    let shown = Rc::new(RefCell::new(Vec::new()));
    let ticks = Cell::new(0);
    start(root, {
        let shown = shown.clone();
        move |windows| {
            // A few ticks, so that a window too many would have appeared.
            ticks.set(ticks.get() + 1);
            if ticks.get() < 3 || windows.len() < count {
                return false;
            }
            *shown.borrow_mut() = windows
                .iter()
                .filter_map(|window| match window.location(Side::Left) {
                    Location::Local(path) => Some(path),
                    _ => None,
                })
                .collect();
            act(&windows[0], "quit");
            true
        }
    });
    let mut shown = shown.take();
    shown.sort();
    shown
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn quit_saves_every_window_for_the_next_start_but_not_the_closed_ones() {
    let root = folders("quit-restore");
    set_restore_all(&root, true);
    let step = Cell::new(0);
    start(&root, {
        let root = root.clone();
        move |windows| {
            step.set(step.get() + 1);
            match step.get() {
                1 | 2 => act(&windows[0], "new-window"),
                3 => {
                    assert_eq!(windows.len(), 3);
                    show(windows, &root, &["one", "two", "three"]);
                }
                4 => windows[2].set_default_size(900, 650),
                // Closed on its own before Quit: it must not come back.
                5 => windows[2].close(),
                _ => {
                    assert_eq!(windows.len(), 2);
                    windows[1].set_default_size(950, 640);
                    act(&windows[1], "quit");
                    return true;
                }
            }
            false
        }
    });
    assert_eq!(saved_folders(&root), ["one", "two"]);
    let store = SessionStore::open(Some(&root.join("config"))).unwrap();
    assert!(
        store
            .session()
            .windows
            .iter()
            .any(|window| (window.window.width, window.window.height) == (950, 640))
    );
    assert_eq!(restored(&root, 2), [root.join("one"), root.join("two")]);
    // With the setting off, a start opens one window, as before.
    set_restore_all(&root, false);
    assert_eq!(restored(&root, 1).len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_the_windows_one_by_one_saves_only_the_last() {
    let root = folders("quit-one-by-one");
    set_restore_all(&root, true);
    let step = Cell::new(0);
    start(&root, {
        let root = root.clone();
        move |windows| {
            step.set(step.get() + 1);
            match step.get() {
                1 => act(&windows[0], "new-window"),
                2 => show(windows, &root, &["one", "two"]),
                3 => windows[0].close(),
                _ => {
                    windows[0].close();
                    return true;
                }
            }
            false
        }
    });
    assert_eq!(saved_folders(&root), ["two"]);
    let _ = std::fs::remove_dir_all(&root);
}

fn quit_question() -> Option<crate::dialogs::question_dialog::QuestionDialog> {
    session_windows::open_windows().iter().find_map(|window| {
        window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == "quit-question")
            .and_downcast()
    })
}

fn answer(response: &str) {
    let dialog = quit_question().expect("Quit asks");
    dialog.respond(response);
    assert!(pump(&|| quit_question().is_none()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn quit_asks_once_about_running_jobs_and_cancel_leaves_everything_open() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.quit-jobs")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = folders("quit-jobs");
    std::fs::write(root.join("one/file.txt"), b"new").unwrap();
    std::fs::write(root.join("two/file.txt"), b"old").unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let store = Rc::new(RefCell::new(Some(store)));
    let window = |left: &str, right: &str| {
        let config = store.borrow().as_ref().unwrap().config().clone();
        let state = application::fresh_state(
            &config,
            &Location::local(root.join(left)),
            &Location::local(root.join(right)),
        );
        let window = application::build_window(&app, &store, state);
        window.present();
        window
    };
    let first = window("one", "two");
    let second = window("three", "three");
    // A copy that stops at a question: a job that stays.
    first.dispatch(Msg::SwitchActiveTo(Side::Left));
    assert!(pump(&|| !first.panel(Side::Left).entries().is_empty()));
    first
        .panel(Side::Left)
        .select_location(&Location::local(root.join("one/file.txt")));
    act(&first, "copy");
    assert!(pump(&|| first.operations().test_has_form()));
    first.operations().test_submit_form("Copy");
    assert!(pump(&|| first.operations().test_question().is_some()));

    act(&second, "quit");
    assert!(pump(&|| quit_question().is_some()));
    // Quit again from the other window: still one question.
    act(&first, "quit");
    answer("cancel");
    assert_eq!(session_windows::open_windows().len(), 2);
    assert_eq!(first.operations().job_count(), 1);
    assert!(first.operations().test_question().is_some());

    act(&second, "quit");
    assert!(pump(&|| quit_question().is_some()));
    answer("quit");
    assert!(pump(&|| first.operations().job_count() == 0));
    assert_eq!(std::fs::read(root.join("two/file.txt")).unwrap(), b"old");
    // The windows stay open until the end, so that all of them are saved.
    assert_eq!(session_windows::open_windows().len(), 2);
    first.close();
    second.close();
    let _ = std::fs::remove_dir_all(&root);
}

/// Presses Ctrl+Shift+Q in `window`: runs the shortcut its controllers hold
/// for the key and returns whether it took the key.
fn press_quit(window: &impl IsA<gtk::Window>) -> bool {
    let expected = gtk::ShortcutTrigger::parse_string("<Control><Shift>q")
        .unwrap()
        .to_string();
    let controllers = window.as_ref().observe_controllers();
    (0..controllers.n_items())
        .filter_map(|index| {
            controllers
                .item(index)
                .and_downcast::<gtk::ShortcutController>()
        })
        .flat_map(|controller| {
            (0..controller.n_items())
                .filter_map(move |index| controller.item(index).and_downcast::<gtk::Shortcut>())
        })
        .filter(|shortcut| {
            shortcut
                .trigger()
                .is_some_and(|trigger| trigger.to_string() == expected)
        })
        .any(|shortcut| {
            shortcut.action().unwrap().activate(
                gtk::ShortcutActionFlags::empty(),
                window.as_ref(),
                None,
            )
        })
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_quit_keys_work_over_tool_pages_and_in_other_windows() {
    let root = folders("quit-everywhere");
    std::fs::write(root.join("one/file.txt"), b"new").unwrap();
    std::fs::write(root.join("two/file.txt"), b"old").unwrap();
    start(&root, {
        let root = root.clone();
        let step = Cell::new(0);
        move |windows| {
            let window = &windows[0];
            match step.get() {
                0 => {
                    show(windows, &root, &["one"]);
                    window.dispatch(Msg::SwitchActiveTo(Side::Right));
                    window.dispatch(Msg::OpenTabAt(Location::local(root.join("two"))));
                    window.dispatch(Msg::SwitchActiveTo(Side::Left));
                    assert!(pump(&|| !window.panel(Side::Left).entries().is_empty()));
                    window
                        .panel(Side::Left)
                        .select_location(&Location::local(root.join("one/file.txt")));
                    // A copy that stops at a question: a job that stays.
                    act(window, "copy");
                    assert!(pump(&|| window.operations().test_has_form()));
                    window.operations().test_submit_form("Copy");
                    assert!(pump(&|| window.operations().test_question().is_some()));
                    // The job progress window.
                    let id = window.operations().test_job_ids()[0];
                    window.operations().test_show_progress(id);
                    let progress = window.operations().test_progress_window().unwrap();
                    assert!(press_quit(&progress));
                    assert!(pump(&|| quit_question().is_some()));
                    // The progress window would cover the question.
                    assert!(window.operations().test_progress_window().is_none());
                    answer("cancel");
                    assert!(pump(&|| window
                        .operations()
                        .test_progress_window()
                        .is_some()));
                    window.operations().test_progress_window().unwrap().close();
                    act(window, "view");
                    assert!(pump(&|| crate::window::inline_host::any_active(window)));
                }
                1 => {
                    // A tool shown in the window.
                    assert!(press_quit(window));
                    assert!(pump(&|| quit_question().is_some()));
                    answer("cancel");
                    // The shortcut editor records the keys itself.
                    let capture = adw::Dialog::new();
                    capture.set_widget_name(crate::window::quit::CAPTURE_DIALOG);
                    capture.set_child(Some(&gtk::Label::new(Some("capture"))));
                    capture.present(Some(window));
                    assert!(!press_quit(window));
                    assert!(quit_question().is_none());
                    capture.force_close();
                }
                _ => {
                    assert!(press_quit(window));
                    assert!(pump(&|| quit_question().is_some()));
                    answer("quit");
                    return true;
                }
            }
            step.set(step.get() + 1);
            false
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

fn question_body() -> String {
    quit_question().expect("the question is open").body()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_quit_question_follows_the_jobs_and_quits_after_the_last_one() {
    let root = folders("quit-follows");
    let step = Cell::new(0);
    // `start` asserts that the application ended by itself.
    start(&root, move |windows| {
        let window = &windows[0];
        let operations = window.operations();
        operations.test_insert_job(1, "Copy", Side::Left);
        operations.test_insert_job(2, "Delete", Side::Left);
        step.set(step.get() + 1);
        act(window, "quit");
        assert!(pump(&|| quit_question().is_some()));
        assert!(question_body().starts_with("2 file operations are still running"));
        operations.test_finish_job(1, lcmd_core::Outcome::Ok);
        assert!(pump(&|| question_body().starts_with("1 file operation is")));
        // What the user chose to skip does not keep lcmd open.
        operations.test_finish_job(
            2,
            lcmd_core::Outcome::Partial {
                errors: Vec::new(),
                skipped: vec![Location::local("/skipped")],
                links: lcmd_core::LeftOutLinks::default(),
            },
        );
        true
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// As a logout asks: by closing the last window.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_job_that_failed_keeps_the_question_of_a_closing_window_open() {
    let root = folders("quit-failed");
    let step = Cell::new(0);
    let ticks = Cell::new(0);
    start(&root, move |windows| {
        let window = &windows[0];
        if step.replace(1) == 0 {
            window.operations().test_insert_job(1, "Copy", Side::Left);
            window.close();
            assert!(pump(&|| quit_question().is_some()));
            window
                .operations()
                .test_finish_job(1, lcmd_core::Outcome::Failed("disk full".into()));
            return false;
        }
        ticks.set(ticks.get() + 1);
        if ticks.get() < 5 {
            return false;
        }
        let body = question_body();
        assert!(!body.contains("still running"), "{body}");
        assert!(body.contains("Copy"), "{body}");
        answer("cancel");
        assert_eq!(session_windows::open_windows().len(), 1);
        // Nothing left to lose: closing now quits at once.
        window.close();
        true
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// The same with a real job: the copy waits at its question, and the answer
/// lets it end.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_quit_question_quits_when_a_copy_is_answered_and_done() {
    let root = folders("quit-after-copy");
    std::fs::write(root.join("one/file.txt"), b"new").unwrap();
    std::fs::write(root.join("two/file.txt"), b"old").unwrap();
    let step = Cell::new(0);
    start(&root, {
        let root = root.clone();
        move |windows| {
            let window = &windows[0];
            if step.replace(1) == 0 {
                show(windows, &root, &["one"]);
                window.dispatch(Msg::SwitchActiveTo(Side::Right));
                window.dispatch(Msg::OpenTabAt(Location::local(root.join("two"))));
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                return false;
            }
            window
                .panel(Side::Left)
                .select_location(&Location::local(root.join("one/file.txt")));
            act(window, "copy");
            assert!(pump(&|| window.operations().test_has_form()));
            window.operations().test_submit_form("Copy");
            assert!(pump(&|| window.operations().test_question().is_some()));
            act(window, "quit");
            assert!(pump(&|| quit_question().is_some()));
            window
                .operations()
                .test_question()
                .unwrap()
                .respond("overwrite");
            true
        }
    });
    assert_eq!(std::fs::read(root.join("two/file.txt")).unwrap(), b"new");
    let _ = std::fs::remove_dir_all(&root);
}

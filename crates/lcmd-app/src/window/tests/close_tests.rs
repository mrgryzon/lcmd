//! GUI tests of closing a main window: the question before running jobs,
//! unsaved edits or unapplied changes are lost.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{ConfigStore, Location, Msg, Side, ViewerOpenIn};
use libadwaita as adw;

use super::quit_tests::{act, folders, pump, saved_folders, show, start};
use crate::application;
use crate::dialogs::question_dialog::QuestionDialog;
use crate::window::{LcmdWindow, session_windows};

/// The questions named `name` over any open window.
fn questions(name: &str) -> Vec<QuestionDialog> {
    session_windows::open_windows()
        .iter()
        .flat_map(|window| {
            let dialogs = window.dialogs();
            (0..dialogs.n_items())
                .filter_map(|index| dialogs.item(index).and_downcast::<QuestionDialog>())
                .filter(|dialog| dialog.widget_name() == name)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn the_question(name: &str) -> QuestionDialog {
    assert!(pump(&|| questions(name).len() == 1), "one {name}");
    questions(name).remove(0)
}

fn answer(name: &str, response: &str) {
    the_question(name).respond(response);
    assert!(pump(&|| questions(name).is_empty()));
}

fn is_open(window: &LcmdWindow) -> bool {
    session_windows::open_windows().contains(window)
}

/// The application is not running in these tests, so a confirmed quit leaves
/// the window open: once the quit is through, it closes at once.
fn close_after_quit(window: &LcmdWindow) {
    assert!(pump(&|| {
        window.close();
        !is_open(window)
    }));
    assert_eq!(questions("quit-question").len(), 0);
}

/// Builds windows without running the application.
struct Manual {
    app: adw::Application,
    store: Rc<RefCell<Option<ConfigStore>>>,
    root: PathBuf,
}

impl Manual {
    fn new(id: &str, sync: ViewerOpenIn) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = folders(id);
        std::fs::write(root.join("one/file.txt"), b"new").unwrap();
        std::fs::write(root.join("two/file.txt"), b"old").unwrap();
        let mut store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        store.config_mut().tool_windows.sync = sync;
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            root,
        }
    }

    /// A window with its panels listed and the left one active.
    fn window(&self, left: &str, right: &str) -> LcmdWindow {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let state = application::fresh_state(
            &config,
            &Location::local(self.root.join(left)),
            &Location::local(self.root.join(right)),
        );
        let window = application::build_window(&self.app, &self.store, state);
        window.present();
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        assert!(pump(&|| !window.is_loading()));
        window
    }

    fn cursor_on_file(&self, window: &LcmdWindow, side: Side, folder: &str) {
        assert!(pump(&|| !window.panel(side).entries().is_empty()));
        window
            .panel(side)
            .select_location(&Location::local(self.root.join(folder).join("file.txt")));
    }

    /// A copy of `one/file.txt` over `two/file.txt` that stops at a question:
    /// a job that stays.
    fn stuck_copy(&self, window: &LcmdWindow) {
        self.cursor_on_file(window, Side::Left, "one");
        act(window, "copy");
        assert!(pump(&|| window.operations().test_has_form()));
        window.operations().test_submit_form("Copy");
        assert!(pump(&|| window.operations().test_question().is_some()));
    }

    /// Opens "Compare by content" of `one` and `two` and copies the left
    /// content over the right one, unsaved.
    fn unsaved_compare(&self, window: &LcmdWindow) {
        self.cursor_on_file(window, Side::Right, "two");
        self.cursor_on_file(window, Side::Left, "one");
        act(window, "compare");
        let copy = || find("compare-copy-right").and_downcast::<gtk::Button>();
        assert!(pump(&|| {
            copy().is_some_and(|button| button.is_sensitive() && button.is_mapped())
        }));
        copy().unwrap().emit_clicked();
        assert!(pump(&|| crate::sync_window::compare_view::has_unsaved(
            None
        )));
    }
}

impl Drop for Manual {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn find(name: &str) -> Option<gtk::Widget> {
    let mut pending: Vec<gtk::Widget> = gtk::Window::list_toplevels();
    while let Some(widget) = pending.pop() {
        if widget.widget_name() == name {
            return Some(widget);
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            pending.push(current);
        }
    }
    None
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_the_last_window_asks_about_a_running_job_and_then_ends_lcmd() {
    let root = folders("close-last-job");
    std::fs::write(root.join("one/file.txt"), b"new").unwrap();
    std::fs::write(root.join("two/file.txt"), b"old").unwrap();
    let step = Rc::new(Cell::new(0));
    start(&root, {
        let root = root.clone();
        move |windows| {
            let window = &windows[0];
            match step.get() {
                0 => {
                    show(windows, &root, &["one"]);
                    window.dispatch(Msg::SwitchActiveTo(Side::Right));
                    window.dispatch(Msg::OpenTabAt(Location::local(root.join("two"))));
                    window.dispatch(Msg::SwitchActiveTo(Side::Left));
                }
                1 => {
                    if window.panel(Side::Left).entries().is_empty() {
                        return false;
                    }
                    window
                        .panel(Side::Left)
                        .select_location(&Location::local(root.join("one/file.txt")));
                    act(window, "copy");
                }
                2 => {
                    if !window.operations().test_has_form() {
                        return false;
                    }
                    window.operations().test_submit_form("Copy");
                }
                3 => {
                    if window.operations().test_question().is_none() {
                        return false;
                    }
                    window.close();
                    assert_eq!(questions("quit-question").len(), 1);
                    // Closing or quitting again only presents the question.
                    window.close();
                    act(window, "quit");
                    assert_eq!(questions("quit-question").len(), 1);
                    assert!(is_open(window));
                    questions("quit-question")[0].respond("cancel");
                }
                4 => {
                    assert_eq!(questions("quit-question").len(), 0);
                    assert!(is_open(window) && window.is_visible());
                    assert_eq!(window.operations().job_count(), 1);
                    window.close();
                    assert_eq!(questions("quit-question").len(), 1);
                    questions("quit-question")[0].respond("quit");
                    // Another close request while quitting changes nothing.
                    window.close();
                    return true;
                }
                _ => return false,
            }
            step.set(step.get() + 1);
            false
        }
    });
    assert_eq!(std::fs::read(root.join("two/file.txt")).unwrap(), b"old");
    assert_eq!(saved_folders(&root), ["one"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_one_of_several_windows_asks_only_about_what_is_in_it() {
    let manual = Manual::new("close-one-of-many", ViewerOpenIn::WindowOverlay);
    let edits = manual.window("one", "two");
    let worker = manual.window("one", "two");
    let idle = manual.window("three", "three");
    manual.unsaved_compare(&edits);
    manual.stuck_copy(&worker);

    // Nothing in it to lose: it closes at once, and the job goes on.
    idle.close();
    assert!(!is_open(&idle));
    assert_eq!(questions("close-question").len(), 0);
    assert_eq!(worker.operations().job_count(), 1);

    edits.close();
    let question = the_question("close-question");
    assert_eq!(
        question.body(),
        "Unsaved changes in compared files will be lost."
    );
    edits.close();
    the_question("close-question");
    assert!(is_open(&edits));
    answer("close-question", "cancel");
    assert!(is_open(&edits));
    assert!(crate::sync_window::compare_view::has_unsaved(None));

    edits.close();
    answer("close-question", "close");
    assert!(pump(&|| !is_open(&edits)), "the window closed");
    assert_eq!(questions("quit-question").len(), 0);
    assert_eq!(worker.operations().job_count(), 1);
    assert_eq!(
        std::fs::read(manual.root.join("two/file.txt")).unwrap(),
        b"old"
    );

    // Now the last one: the job is what would be lost.
    worker.close();
    answer("quit-question", "cancel");
    assert_eq!(worker.operations().job_count(), 1);
    worker.close();
    answer("quit-question", "quit");
    assert!(pump(&|| worker.operations().job_count() == 0));
    close_after_quit(&worker);
}

/// The window asked about becomes the last one before the answer: its job is
/// then asked about too, and Cancel keeps the unsaved edits.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_window_that_became_the_last_one_asks_again() {
    let manual = Manual::new("close-became-last", ViewerOpenIn::WindowOverlay);
    let edits = manual.window("one", "two");
    let other = manual.window("one", "two");
    manual.unsaved_compare(&edits);
    manual.stuck_copy(&other);

    edits.close();
    the_question("close-question");
    // Closing moves the job's question away first, as with any dialog.
    other.close();
    assert!(is_open(&other));
    other.close();
    assert!(!is_open(&other));
    assert!(pump(&|| edits.operations().test_question().is_some()));
    edits.operations().test_question().unwrap().close();
    the_question("close-question").respond("close");
    let question = the_question("quit-question");
    assert!(question.body().contains("still running"));
    assert!(question.body().contains("compared files"));
    answer("quit-question", "cancel");
    assert!(is_open(&edits));
    assert!(crate::sync_window::compare_view::has_unsaved(None));
    edits.close();
    answer("quit-question", "quit");
    assert!(pump(&|| edits.operations().job_count() == 0));
    close_after_quit(&edits);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_a_window_asks_about_its_unapplied_properties() {
    let manual = Manual::new("close-properties", ViewerOpenIn::WindowOverlay);
    let first = manual.window("one", "two");
    let second = manual.window("three", "three");
    manual.cursor_on_file(&first, Side::Left, "one");
    first
        .interactions()
        .open_properties(crate::properties::Page::Permissions);
    // Something to change: a permission bit, on Windows the read-only
    // attribute (`FILE_ATTRIBUTE_READONLY`).
    let bit = if cfg!(windows) {
        "properties-bit-0001"
    } else {
        "properties-bit-0020"
    };
    assert!(pump(&|| find(bit).is_some()));
    find(bit).unwrap().activate();

    // The dialog itself asks, and Cancel keeps it and the window.
    first.close();
    let discard = || {
        first
            .visible_dialog()
            .and_downcast::<QuestionDialog>()
            .filter(|dialog| dialog.has_response("discard"))
    };
    assert!(pump(&|| discard().is_some()));
    assert!(is_open(&first));
    discard().unwrap().respond("cancel");
    assert!(pump(&|| discard().is_none()));
    assert!(is_open(&first));
    // The other window has nothing of its own to lose.
    second.close();
    assert!(!is_open(&second));
}

/// A compare window of its own would vanish with the application when the last
/// main window closes, so its edits are asked about.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_the_last_window_asks_about_edits_in_a_compare_window() {
    let manual = Manual::new("close-tool-window", ViewerOpenIn::SeparateWindow);
    let window = manual.window("one", "two");
    manual.unsaved_compare(&window);
    let tool_windows = || {
        gtk::Window::list_toplevels()
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Window>())
            .filter(|tool| tool.is_visible() && !tool.is::<LcmdWindow>())
            .count()
    };
    assert_eq!(tool_windows(), 1);

    window.close();
    answer("quit-question", "cancel");
    assert!(is_open(&window));
    assert_eq!(tool_windows(), 1);
    window.close();
    answer("quit-question", "quit");
    assert!(pump(&|| tool_windows() == 0));
    assert_eq!(
        std::fs::read(manual.root.join("two/file.txt")).unwrap(),
        b"old"
    );
    close_after_quit(&window);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_a_window_with_nothing_to_lose_ends_lcmd_at_once() {
    let root = folders("close-nothing");
    start(&root, {
        let root = root.clone();
        move |windows| {
            show(windows, &root, &["three"]);
            windows[0].close();
            assert_eq!(session_windows::open_windows().len(), 0);
            true
        }
    });
    assert_eq!(saved_folders(&root), ["three"]);
    let _ = std::fs::remove_dir_all(&root);
}

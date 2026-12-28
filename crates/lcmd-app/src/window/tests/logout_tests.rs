//! GUI tests of the logout inhibitor and of an end of the session while jobs
//! run. The test display has no session manager: what is looked at is what the
//! inhibitor would say.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Location, Msg, Outcome, Side};

use super::quit_tests::{act, folders, pump, show, start};
use crate::window::logout;

/// Runs the main loop for `time`.
fn settle(time: Duration) {
    let until = Instant::now() + time;
    pump(&|| Instant::now() >= until);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_logout_inhibitor_is_held_while_jobs_last() {
    let root = folders("logout-inhibit");
    start(&root, move |windows| {
        let window = &windows[0];
        let operations = window.operations();
        assert_eq!(logout::held_reason(), None);

        // A job that ends at once is not worth telling.
        operations.test_insert_job(1, "Copy", Side::Left);
        settle(Duration::from_millis(300));
        assert_eq!(logout::held_reason(), None);
        operations.test_finish_job(1, Outcome::Ok);
        settle(Duration::from_millis(1500));
        assert_eq!(logout::held_reason(), None);

        operations.test_insert_job(2, "Copy", Side::Left);
        operations.test_insert_job(3, "Delete", Side::Left);
        assert!(pump(&|| logout::held_reason().is_some()));
        // Short enough for GNOME's dialog, which cuts after some forty
        // characters.
        assert_eq!(logout::held_reason().unwrap(), "2 tasks");
        operations.test_finish_job(2, Outcome::Ok);
        assert!(pump(&|| logout::held_reason().as_deref() == Some("Delete")));
        operations.test_finish_job(3, Outcome::Ok);
        assert!(pump(&|| logout::held_reason().is_none()));
        act(window, "quit");
        true
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn an_end_of_the_session_cancels_the_jobs_and_waits_for_them() {
    let root = folders("logout-end");
    std::fs::write(root.join("one/file.txt"), b"new").unwrap();
    std::fs::write(root.join("two/file.txt"), b"old").unwrap();
    let kept = Rc::new(RefCell::new(None));
    start(&root, {
        let root = root.clone();
        let kept = kept.clone();
        let step = Cell::new(0);
        move |windows| {
            let window = &windows[0];
            step.set(step.get() + 1);
            if step.get() == 1 {
                show(windows, &root, &["one"]);
                window.dispatch(Msg::SwitchActiveTo(Side::Right));
                window.dispatch(Msg::OpenTabAt(Location::local(root.join("two"))));
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                return false;
            }
            assert!(pump(&|| !window.panel(Side::Left).entries().is_empty()));
            window
                .panel(Side::Left)
                .select_location(&Location::local(root.join("one/file.txt")));
            // A copy that stops at a question: a job that stays.
            act(window, "copy");
            assert!(pump(&|| window.operations().test_has_form()));
            window.operations().test_submit_form("Copy");
            assert!(pump(&|| window.operations().test_question().is_some()));
            assert_eq!(window.operations().test_unfinished_jobs(), 1);
            *kept.borrow_mut() = Some(Rc::clone(window.operations()));
            // What GTK does when the session ends: no question.
            window.application().unwrap().quit();
            true
        }
    });
    let operations = kept.take().expect("the copy was started");
    assert_eq!(operations.test_unfinished_jobs(), 0);
    assert_eq!(std::fs::read(root.join("two/file.txt")).unwrap(), b"old");
    let _ = std::fs::remove_dir_all(&root);
}

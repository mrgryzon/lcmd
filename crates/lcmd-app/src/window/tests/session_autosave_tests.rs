//! GUI tests of saving the session while lcmd runs and when a signal ends it.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, SystemTime};

use gtk::prelude::*;
use lcmd_core::{Msg, SessionStore, Side};

use super::quit_tests::{folders, saved_folders, show, start};
use crate::window::session_autosave;

/// The folder the left panel of the saved window shows, once there is a file.
fn saved(root: &Path) -> Option<String> {
    if !root.join("config/session.toml").exists() {
        return None;
    }
    let store = SessionStore::open(Some(&root.join("config"))).ok()?;
    let panel = &store.session().windows.first()?.panels[0];
    let path = panel.tabs.get(panel.active_tab)?.location.path.clone()?;
    Some(path.file_name()?.to_string_lossy().into_owned())
}

fn written(root: &Path) -> SystemTime {
    std::fs::metadata(root.join("config/session.toml"))
        .and_then(|data| data.modified())
        .unwrap()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_change_is_saved_after_a_while_and_without_one_nothing_wakes() {
    let root = folders("autosave");
    session_autosave::set_delay(Duration::from_millis(300));
    let step = Cell::new(0);
    let ticks = Cell::new(0);
    let before = Cell::new(SystemTime::UNIX_EPOCH);
    start(&root, {
        let root = root.clone();
        move |windows| {
            let window = &windows[0];
            ticks.set(ticks.get() + 1);
            match step.get() {
                0 => {
                    show(windows, &root, &["one"]);
                    step.set(1);
                }
                // Saved while lcmd runs, and no timer is left behind.
                1 if saved(&root).as_deref() == Some("one") => {
                    step.set(2);
                    ticks.set(0);
                }
                2 if ticks.get() > 8 && !session_autosave::is_armed() => {
                    before.set(written(&root));
                    // A message that changes nothing the file keeps.
                    window.dispatch(Msg::SwitchActiveTo(Side::Left));
                    assert!(session_autosave::is_armed());
                    step.set(3);
                    ticks.set(0);
                }
                3 if ticks.get() > 4 => {
                    assert!(!session_autosave::is_armed());
                    assert_eq!(written(&root), before.get(), "written without a change");
                    // Only the size of the window: no message of the store.
                    window.set_default_size(1000, 700);
                    assert!(session_autosave::is_armed());
                    step.set(4);
                }
                4 if written(&root) != before.get() => {
                    gio::prelude::ActionGroupExt::activate_action(window, "quit", None);
                    return true;
                }
                _ => {}
            }
            false
        }
    });
    assert_eq!(saved_folders(&root), ["one"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// `signal` ends lcmd without a question, with the session saved.
#[cfg(unix)]
fn a_signal_saves_and_quits(id: &str, signal: i32) {
    let root = folders(id);
    let step = Cell::new(0);
    start(&root, {
        let root = root.clone();
        move |windows| {
            step.set(step.get() + 1);
            if step.get() == 1 {
                show(windows, &root, &["two"]);
                return false;
            }
            // Long before the timer's time: only the signal can save.
            assert_eq!(saved(&root), None);
            signal_hook::low_level::raise(signal).unwrap();
            true
        }
    });
    assert_eq!(saved_folders(&root), ["two"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn sigterm_saves_the_session_and_quits() {
    a_signal_saves_and_quits("sigterm", signal_hook::consts::SIGTERM);
}

#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn sighup_saves_the_session_and_quits() {
    a_signal_saves_and_quits("sighup", signal_hook::consts::SIGHUP);
}

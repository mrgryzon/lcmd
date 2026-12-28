//! GUI tests of the question about programs that run in the terminal panel,
//! asked before quitting and before closing a window, with a real shell.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::ObjectSubclassIsExt as _;
use lcmd_app::terminal::{Running, Terminal};
use lcmd_core::{ConfigStore, Location};
use libadwaita as adw;

use super::quit_tests::{act, folders, pump};
use crate::application;
use crate::window::{LcmdWindow, logout, quit, session_windows};

/// `count` main windows of one application, each with a shell at its prompt.
fn windows(id: &str, count: usize) -> (std::path::PathBuf, Vec<LcmdWindow>) {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = folders(id);
    let mut store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    store.set("terminal.shell", "bash").unwrap();
    let store = Rc::new(RefCell::new(Some(store)));
    let windows = (0..count)
        .map(|_| {
            let config = store.borrow().as_ref().unwrap().config().clone();
            let folder = Location::local(root.join("one"));
            let state = application::fresh_state(&config, &folder, &folder);
            let window = application::build_window(&app, &store, state);
            window.present();
            window.toggle_terminal();
            assert!(
                pump(&|| window.terminal_is_idle()),
                "the shell has its prompt"
            );
            window
        })
        .collect();
    (root, windows)
}

fn with_terminal<T>(window: &LcmdWindow, look: impl FnOnce(&Terminal) -> T) -> T {
    look(window.imp().terminal.borrow().as_ref().expect("a terminal"))
}

fn runs(window: &LcmdWindow, name: &str) -> bool {
    window.terminal_program() == Some(Running::Named(name.to_owned()))
}

fn start(window: &LcmdWindow, command: &str, name: &str) {
    with_terminal(window, |terminal| {
        terminal.feed(&format!("{command}\n")).unwrap();
    });
    assert!(pump(&|| runs(window, name)), "{name} is in the foreground");
}

fn interrupt(window: &LcmdWindow) {
    with_terminal(window, |terminal| terminal.send_raw(b"\x03"));
    assert!(pump(&|| window.terminal_is_idle()));
}

fn question(name: &str) -> Option<crate::dialogs::question_dialog::QuestionDialog> {
    session_windows::open_windows().iter().find_map(|window| {
        window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == name)
            .and_downcast()
    })
}

/// The body of the open question `name`, which is then answered.
fn answered(name: &str, response: &str) -> String {
    assert!(pump(&|| question(name).is_some()), "{name} is asked");
    let dialog = question(name).unwrap();
    let body = dialog.body().clone();
    dialog.respond(response);
    assert!(pump(&|| question(name).is_none()));
    body
}

fn program(folder: &Path, name: &str) -> std::path::PathBuf {
    let path = folder.join(name);
    std::fs::copy("/bin/cat", &path).unwrap();
    path
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn only_a_program_in_the_foreground_is_asked_about() {
    let (root, windows) = windows("terminal-quit", 1);
    let window = &windows[0];
    // A shell at its prompt, and one with a job in the background only.
    assert_eq!(window.terminal_program(), None);
    assert!(quit::may_close(window));
    with_terminal(window, |terminal| terminal.feed("sleep 100 &\n").unwrap());
    let ran = root.join("ran");
    assert!(pump(&|| window.terminal_is_idle()));
    with_terminal(window, |terminal| {
        terminal
            .feed(&format!("touch '{}'\n", ran.display()))
            .unwrap();
    });
    assert!(pump(&|| ran.exists() && window.terminal_is_idle()));
    assert_eq!(window.terminal_program(), None);
    assert!(quit::may_close(window));

    // In the foreground: named without its arguments, and Cancel leaves it.
    assert_eq!(logout::held_reason(), None);
    start(window, "sleep 100", "sleep");
    // A logout is told, also about a program that prints nothing.
    assert!(pump(
        &|| logout::held_reason().as_deref() == Some("Terminal: sleep")
    ));
    // Every part of it, in the few characters the desktop shows.
    window
        .operations()
        .test_insert_job(7, "Copy", lcmd_core::Side::Left);
    logout::changed();
    assert!(pump(
        &|| logout::held_reason().as_deref() == Some("Copy, terminal: sleep")
    ));
    window
        .operations()
        .test_finish_job(7, lcmd_core::Outcome::Ok);
    act(window, "quit");
    assert_eq!(
        answered("quit-question", "cancel"),
        "“sleep” is still running in the terminal and will be stopped."
    );
    assert!(runs(window, "sleep"), "it still runs");
    interrupt(window);
    assert!(pump(&|| logout::held_reason().is_none()));
    assert!(quit::may_close(window));

    // As an editor, which waits for the keyboard; closing the window asks too.
    let editor = program(&root, "vim");
    start(window, &format!("'{}'", editor.display()), "vim");
    window.close();
    assert_eq!(
        answered("quit-question", "cancel"),
        "“vim” is still running in the terminal and will be stopped."
    );
    assert!(runs(window, "vim"));
    interrupt(window);

    // A name longer than the kernel keeps is whole.
    let long = program(&root, "a-rather-long-program-name");
    start(
        window,
        &format!("'{}'", long.display()),
        "a-rather-long-program-name",
    );
    interrupt(window);

    // A shell that ended by itself is not asked about.
    with_terminal(window, |terminal| terminal.feed("exit\n").unwrap());
    assert!(pump(&|| with_terminal(window, Terminal::is_stopped)));
    assert_eq!(window.terminal_program(), None);
    assert!(quit::may_close(window));
    window.destroy();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn two_windows_count_their_programs_and_closing_one_stops_only_its_own() {
    let (root, windows) = windows("terminal-windows", 2);
    let (first, second) = (&windows[0], &windows[1]);
    start(first, "sleep 100", "sleep");
    let editor = program(&root, "vim");
    start(second, &format!("'{}'", editor.display()), "vim");

    act(first, "quit");
    assert_eq!(
        answered("quit-question", "cancel"),
        "2 programs are still running in terminals and will be stopped."
    );
    assert!(runs(first, "sleep") && runs(second, "vim"));

    // One of several windows: only its own program, and one question.
    second.close();
    assert_eq!(
        answered("close-question", "cancel"),
        "“vim” is still running in the terminal and will be stopped."
    );
    assert!(runs(second, "vim"));
    second.close();
    answered("close-question", "close");
    assert!(pump(&|| session_windows::open_windows().len() == 1));
    assert!(question("close-question").is_none(), "not asked again");
    assert!(runs(first, "sleep"));
    interrupt(first);
    first.close();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn cancel_gives_the_focus_back_to_the_terminal() {
    let (root, windows) = windows("terminal-focus", 1);
    let window = &windows[0];
    start(window, "sleep 100", "sleep");
    window.focus_terminal_panel();
    assert!(pump(&|| window.is_active() && window.terminal_has_focus()));

    for close in [false, true] {
        if close {
            window.close();
        } else {
            act(window, "quit");
        }
        answered("quit-question", "cancel");
        // What gives the focus back runs after the question has closed.
        let settled = std::time::Instant::now() + std::time::Duration::from_millis(300);
        pump(&|| std::time::Instant::now() > settled);
        assert!(window.terminal_has_focus(), "close: {close}");
    }
    interrupt(window);
    window.destroy();
    let _ = std::fs::remove_dir_all(&root);
}

//! Windows: no input-method message filter is left behind when a list that a
//! search entry captures keys from goes away with the focus in it (see
//! `window/ime_focus.rs`). GTK then reports a critical for every later window
//! message, or crashes. Ignored: run in its own process
//! (`tools\test-windows.ps1 -Ignored`).

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

thread_local! {
    static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn settle() {
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Real keys: each is a window message that runs the filters.
fn press(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .expect("send keys");
    assert!(status.success(), "key injection failed");
    settle();
}

/// A search entry over a list with one row, as in "Open with".
fn searched_list() -> (gtk::Box, gtk::ListBoxRow) {
    let search = gtk::SearchEntry::new();
    let list = gtk::ListBox::new();
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&gtk::Label::new(Some("Row"))));
    list.append(&row);
    search.set_key_capture_widget(Some(&list));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&search);
    content.append(&list);
    (content, row)
}

fn assert_no_filter_left(what: &str) {
    press(&["Down", "Up", "Down", "Up"]);
    let logged = LOGGED.with(|logged| logged.borrow().clone());
    assert!(
        !logged.iter().any(|message| message.contains("IM_CONTEXT")),
        "{what}: {logged:?}"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_list_closed_with_the_focus_leaves_no_input_method_behind() {
    glib::log_set_default_handler(|_, _, message| {
        eprintln!("{message}");
        LOGGED.with(|logged| logged.borrow_mut().push(message.to_owned()));
    });
    adw::init().unwrap();
    crate::window::ime_focus::install();
    let place = gtk::Box::new(gtk::Orientation::Vertical, 0);
    // The other widgets take no focus, as after a context menu: nothing gets
    // the focus back when a dialog closes.
    let window = adw::Window::builder()
        .default_width(600)
        .default_height(500)
        .content(&place)
        .build();
    window.present();
    wait("the active window", &|| window.is_active());

    for round in 0..3 {
        // A dialog inside the window.
        let (content, row) = searched_list();
        let dialog = adw::Dialog::builder().child(&content).build();
        dialog.present(Some(&window));
        wait("the dialog", &|| row.is_mapped());
        settle();
        row.grab_focus();
        assert!(row.has_focus());
        dialog.force_close();
        drop((dialog, content, row));
        settle();
        assert_no_filter_left(&format!("dialog, round {round}"));

        // Content that is taken out.
        let (content, row) = searched_list();
        place.append(&content);
        wait("the content", &|| row.is_mapped());
        row.grab_focus();
        assert!(row.has_focus());
        place.remove(&content);
        drop((content, row));
        settle();
        assert_no_filter_left(&format!("content, round {round}"));

        // A window of its own.
        let (content, row) = searched_list();
        let other = gtk::Window::builder()
            .transient_for(&window)
            .child(&content)
            .build();
        other.present();
        wait("the other window", &|| other.is_active() && row.is_mapped());
        row.grab_focus();
        assert!(row.has_focus());
        other.destroy();
        drop((other, content, row));
        wait("the first window again", &|| window.is_active());
        assert_no_filter_left(&format!("window, round {round}"));
    }
}

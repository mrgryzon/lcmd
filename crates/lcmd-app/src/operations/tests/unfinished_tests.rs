//! GUI tests of the message about files an earlier run left unfinished.
//! Ignored: each must run in its own process (GTK starts once).

use crate::tests::patience::PATIENCE;
use std::cell::Cell;
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use gtk::prelude::*;
use lcmd_core::Location;
use lcmd_core::unfinished::{DIR_NAME, Found, Left};
use libadwaita as adw;

use crate::operations::unfinished::{message, show_for_test};
use crate::window::LcmdWindow;
use crate::window::gui_tests::quit_tests::{act, folders, start};

fn pump(done: &dyn Fn() -> bool) -> bool {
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

fn settle(time: Duration) {
    let until = Instant::now() + time;
    pump(&|| Instant::now() >= until);
}

fn widgets(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone().upcast::<gtk::Widget>()];
    let mut at = 0;
    while at < all.len() {
        let mut child = all[at].first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            all.push(next);
        }
        at += 1;
    }
    all.retain(gtk::Widget::is_mapped);
    all
}

fn label(root: &impl IsA<gtk::Widget>, text: &str) -> Option<gtk::Label> {
    widgets(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .find(|label| label.text().contains(text))
}

fn button(root: &impl IsA<gtk::Widget>, label: &str) -> Option<gtk::Button> {
    widgets(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.label().is_some_and(|text| text == label))
}

fn dialog(window: &LcmdWindow) -> Option<adw::Dialog> {
    adw::prelude::AdwApplicationWindowExt::visible_dialog(window)
}

fn screenshot(window: &LcmdWindow, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    settle(Duration::from_millis(600));
    crate::devtools::window_texture(window)
        .expect("window texture")
        .save_to_png(Path::new(&dir).join(format!("{name}.png")))
        .expect("PNG");
}

/// The notes of a run that was killed while it wrote `files`, in the form in
/// which they are kept.
fn killed_run(root: &Path, files: &[PathBuf]) -> PathBuf {
    let dir = lcmd_core::resolve_state_dir(Some(&root.join("config")))
        .unwrap()
        .join(DIR_NAME);
    std::fs::create_dir_all(&dir).unwrap();
    let mut text = "pid=4711\nstarted=1\nversion=1.0.0\nboot=x\n".to_owned();
    for file in files {
        let metadata = std::fs::metadata(file).unwrap();
        let born = metadata.created().ok().map(|time| {
            u64::try_from(time.duration_since(UNIX_EPOCH).unwrap().as_nanos()).unwrap()
        });
        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let _ = writeln!(
            text,
            r#"{{"kind":"part","place":{{"local":{{"path":{{"Unix":{:?}}},"identity":{{"device":{},"system":0,"index":{},"born":{}}},"file_system":null}}}},"noted":{now}}}"#,
            file.as_os_str().as_bytes(),
            metadata.dev(),
            metadata.ino(),
            born.map_or_else(|| "null".to_owned(), |born| born.to_string()),
        );
    }
    text.push_str(".\n");
    let path = dir.join("1-4711-1.notes");
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_start_after_a_killed_copy_says_what_it_removed() {
    let root = std::fs::canonicalize(folders("unfinished")).unwrap();
    let part = root.join("one/film.mkv.lcmd-part-4711-1");
    std::fs::write(&part, b"half").unwrap();
    let notes = killed_run(&root, std::slice::from_ref(&part));
    let expected = format!(
        "lcmd ended while files were being copied. 1 unfinished file was removed from {}.",
        root.join("one").display()
    );
    start(&root, {
        let part = part.clone();
        move |windows| {
            let window = &windows[0];
            assert!(pump(&|| label(window, &expected).is_some()));
            assert!(!part.exists() && !notes.exists());
            screenshot(window, "unfinished-message-light");
            button(window, "Details").unwrap().emit_clicked();
            assert!(pump(&|| dialog(window).is_some()));
            settle(Duration::from_millis(400));
            let shown = dialog(window).unwrap();
            let list = widgets(&shown)
                .into_iter()
                .find_map(|widget| widget.downcast::<gtk::TextView>().ok())
                .unwrap();
            let buffer = list.buffer();
            let text = buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string();
            assert_eq!(text, format!("{}\nIt was removed.\n", part.display()));
            screenshot(window, "unfinished-dialog-light");
            adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
            screenshot(window, "unfinished-dialog-dark");
            button(&shown, "Close").unwrap().emit_clicked();
            assert!(pump(&|| dialog(window).is_none()));
            act(window, "quit");
            true
        }
    });

    // Nothing was left this time: nothing is said.
    let quiet = Rc::new(Cell::new(0));
    start(&root, move |windows| {
        quiet.set(quiet.get() + 1);
        if quiet.get() < 8 {
            return false;
        }
        assert!(label(&windows[0], "unfinished").is_none());
        act(&windows[0], "quit");
        true
    });
    let _ = std::fs::remove_dir_all(&root);
}

fn left(place: &str) -> Left {
    Left {
        location: Location::local(place),
        reason: "It may not be the file lcmd left there.".to_owned(),
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_message_at_360_pixels_names_what_stayed() {
    let root = folders("unfinishednarrow");
    start(&root, |windows| {
        let window = &windows[0];
        crate::tests::test_input::resize_shown_window(window, 360, 640);
        assert!(pump(&|| window.width() <= 400));
        let found = Found {
            removed: vec!["/media/disk/holiday/film.mkv.lcmd-part-4711-1".into()],
            restored: vec!["/media/disk/holiday/list.txt".into()],
            left: vec![left("/media/disk/holiday/song.mp3.lcmd-part-4711-2")],
            interrupted: true,
        };
        show_for_test(window, &found);
        assert!(pump(&|| label(window, "may still be in").is_some()));
        settle(Duration::from_millis(400));
        let shown = label(window, "may still be in").unwrap();
        assert!(!shown.layout().is_ellipsized(), "the message is cut short");
        screenshot(window, "unfinished-message-360");
        let details = button(window, "Details").unwrap();
        let bounds = details.compute_bounds(window).unwrap();
        assert!(bounds.x() + bounds.width() <= 360.0, "{bounds:?}");
        details.emit_clicked();
        assert!(pump(&|| dialog(window).is_some()));
        screenshot(window, "unfinished-dialog-360");
        assert!(dialog(window).unwrap().width() <= window.width());
        act(window, "quit");
        true
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_message_counts_and_names() {
    let found = |removed: &[&str], restored: &[&str], stays: &[&str], interrupted| {
        message(&Found {
            removed: removed.iter().map(PathBuf::from).collect(),
            restored: restored.iter().map(PathBuf::from).collect(),
            left: stays.iter().map(|place| left(place)).collect(),
            interrupted,
        })
    };
    assert_eq!(
        found(&["/a/x", "/a/y"], &[], &[], true),
        "lcmd ended while files were being copied. 2 unfinished files were removed from /a."
    );
    assert_eq!(
        found(&["/a/x", "/b/y"], &[], &[], false),
        "2 unfinished files were removed."
    );
    assert_eq!(
        found(&[], &["/a/x"], &["/a/y"], false),
        "“y” may still be in /a. “x” has its name back."
    );
    assert_eq!(
        found(&[], &["/a/x", "/a/z"], &["/a/y", "/b/y"], false),
        "2 unfinished files may still be there. 2 files have their names back."
    );
}

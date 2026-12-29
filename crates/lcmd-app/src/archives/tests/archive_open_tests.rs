//! GUI test of Enter on a file inside an archive: the question, Cancel, the
//! extraction into the temporary root and the open, the "Do not ask again"
//! choice, a hostile member name and nested archives. Ignored: each GUI test
//! runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::archives::archive_open::seam;
use crate::window::{LcmdWindow, WindowOptions};

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    while !predicate() && std::time::Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

fn names(window: &LcmdWindow) -> Vec<String> {
    window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .visible_entries()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

fn enter_on(window: &LcmdWindow, name: &str) {
    let panel = window.panel(Side::Left);
    let index = (0..panel.selection().n_items())
        .find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
        .unwrap_or_else(|| panic!("row {name}"));
    panel.selection().set_selected(index);
    window.activate_selected();
}

fn answer(dialog: &crate::dialogs::question_dialog::QuestionDialog, response: &str) {
    dialog.respond(response);
    pump(Duration::from_millis(200));
}

#[test]
#[allow(clippy::too_many_lines)]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn enter_on_a_file_in_an_archive_asks_extracts_and_opens_it() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.archiveopen")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-archive-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let temp = directory.join("temp");
    std::fs::create_dir_all(&temp).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The base is a private folder of the user, as in the app.
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    seam::set_base(&temp);
    let inner = directory.join("inner.zip");
    crate::tests::test_input::write_zip(&inner, &[("deep.odt", "deep")]);
    let inner_bytes = std::fs::read(&inner).unwrap();
    crate::tests::test_input::write_zip(
        &files.join("fixture.zip"),
        &[
            ("hello.odt", b"hello from the archive".to_vec()),
            ("nested.zip", inner_bytes),
        ],
    );
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    assert!(config.archives.confirm_open);
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump(Duration::from_millis(500));
    pump_until("listing", &|| {
        names(&window).contains(&"fixture.zip".to_owned())
    });
    window.open_archive(Location::local(files.join("fixture.zip")));
    pump_until("archive listing", &|| {
        names(&window).contains(&"hello.odt".to_owned())
    });

    // Cancel does nothing.
    enter_on(&window, "hello.odt");
    pump(Duration::from_millis(200));
    let dialog = seam::take_dialog().expect("the question");
    assert_eq!(dialog.heading().as_deref(), Some("Open “hello.odt”?"));
    assert!(dialog.has_response("open") && dialog.has_response("cancel"));
    answer(&dialog, "cancel");
    pump(Duration::from_millis(300));
    assert_eq!(seam::take_opened().len(), 0);
    assert!(
        std::fs::read_dir(&temp).unwrap().next().is_none(),
        "nothing extracted after Cancel"
    );

    // Accepting extracts the member into the private root and opens it.
    enter_on(&window, "hello.odt");
    pump(Duration::from_millis(200));
    let dialog = seam::take_dialog().expect("the question again");
    answer(&dialog, "open");
    pump_until("the open", &|| !seam::peek_opened().is_empty());
    let opened = seam::take_opened();
    assert_eq!(opened.len(), 1, "{opened:?}");
    let path = &opened[0];
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "hello from the archive"
    );
    assert_eq!(path.file_name().unwrap(), "hello.odt");
    let root = temp.join(format!("lcmd-open-{}", std::process::id()));
    assert!(path.starts_with(&root), "{path:?} is not below {root:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for private in [root.clone(), path.parent().unwrap().to_path_buf()] {
            let mode = std::fs::metadata(&private).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{private:?} is {mode:o}");
        }
    }

    // A nested archive is entered, with no question.
    enter_on(&window, "nested.zip");
    pump_until("nested archive", &|| {
        names(&window).contains(&"deep.odt".to_owned())
    });
    assert!(seam::take_dialog().is_none());

    // "Do not ask again" turns the question off and saves it; Preferences
    // lists the setting to turn it back on.
    enter_on(&window, "deep.odt");
    pump(Duration::from_millis(200));
    let dialog = seam::take_dialog().expect("the question for deep.odt");
    let mut all = Vec::new();
    collect(dialog.upcast_ref(), &mut all);
    let remember = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::CheckButton>())
        .find(|check| check.label().as_deref() == Some("Do not ask again"))
        .expect("the check button")
        .clone();
    remember.set_active(true);
    answer(&dialog, "open");
    pump_until("the second open", &|| !seam::peek_opened().is_empty());
    assert_eq!(
        std::fs::read_to_string(&seam::take_opened()[0]).unwrap(),
        "deep"
    );
    assert!(!window.config_snapshot().archives.confirm_open);
    let saved = crate::tests::test_input::config_files_text(&directory.join("config"));
    assert!(saved.contains("confirm_open = false"), "{saved}");
    enter_on(&window, "deep.odt");
    pump_until("a silent open", &|| !seam::peek_opened().is_empty());
    assert!(seam::take_dialog().is_none());
    let _ = seam::take_opened();

    let (close, root_widget) = crate::settings::test_open_archives(&window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root_widget, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
        .find(|row| row.title() == "Ask before opening files from archives")
        .expect("the setting row")
        .clone();
    assert!(!row.is_active());
    row.set_active(true);
    pump(Duration::from_millis(300));
    assert!(window.config_snapshot().archives.confirm_open);
    close();

    // A member named with `..` makes the archive unreadable; one named with
    // backslashes (a plain name on Unix) is extracted under its own name inside
    // the private folder. Nothing lands outside the temporary root.
    crate::tests::test_input::write_zip(
        &files.join("evil.zip"),
        &[("../../escape.txt", "escaped"), ("ok.txt", "fine")],
    );
    window.open_archive(Location::local(files.join("evil.zip")));
    pump(Duration::from_secs(1));
    crate::tests::test_input::write_zip(
        &files.join("slashes.zip"),
        &[("..\\..\\escape.txt", "escaped")],
    );
    window.open_archive(Location::local(files.join("slashes.zip")));
    pump(Duration::from_secs(1));
    // Whatever the archive lists, accepting every file must stay inside the root.
    for name in names(&window) {
        enter_on(&window, &name);
        pump(Duration::from_millis(200));
        if let Some(dialog) = seam::take_dialog() {
            answer(&dialog, "open");
        }
    }
    pump(Duration::from_millis(800));
    let root_check = temp.join(format!("lcmd-open-{}", std::process::id()));
    for path in seam::take_opened() {
        assert!(
            path.starts_with(&root_check),
            "{path:?} escaped {root_check:?}"
        );
    }
    assert!(!directory.join("escape.txt").exists());
    assert!(!files.join("escape.txt").exists());
    assert!(!temp.join("escape.txt").exists());
    assert!(!root_check.join("escape.txt").exists());

    window.close();
    crate::archives::archive_open::remove_own_root();
    assert!(!root.exists());
    let _ = std::fs::remove_dir_all(&directory);
}

/// Marks the member `name` of the zip file at `path` as an executable made on
/// Unix.
#[cfg(unix)]
fn make_executable(path: &std::path::Path, name: &str) {
    let mut bytes = std::fs::read(path).unwrap();
    let entry = (0..bytes.len() - 46)
        .find(|&at| {
            bytes[at..].starts_with(b"PK\x01\x02") && bytes[at + 46..].starts_with(name.as_bytes())
        })
        .expect("the member");
    bytes[entry + 5] = 3; // made by Unix
    bytes[entry + 38..entry + 42].copy_from_slice(&(0o100_755_u32 << 16).to_le_bytes());
    std::fs::write(path, bytes).unwrap();
}

#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines)]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn safe_files_open_at_once_and_everything_doubtful_asks() {
    use std::os::unix::fs::PermissionsExt;
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.archivesafe")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-archive-safe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let files = directory.join("files");
    let temp = directory.join("temp");
    for dir in [&directory.join("config"), &files, &temp] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o700)).unwrap();
    seam::set_base(&temp);
    let archive = files.join("safe.zip");
    crate::tests::test_input::write_zip(
        &archive,
        &[
            ("notes.txt", &b"plain text"[..]),
            ("paper.pdf", b"%PDF-1.7\nsomething"),
            ("fake.jpg", b"not a picture"),
            ("run.sh", b"#!/bin/sh\ntrue\n"),
            ("tool", b"\x7fELF\x02\x01\x01\0\0\0\0\0"),
            ("hidden.txt", b"#!/bin/sh\ntrue\n"),
        ],
    );
    make_executable(&archive, "paper.pdf");
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump_until("listing", &|| {
        names(&window).contains(&"safe.zip".to_owned())
    });
    window.open_archive(Location::local(&archive));
    pump_until("archive listing", &|| {
        names(&window).contains(&"notes.txt".to_owned())
    });
    let shown = |text: &str| {
        let mut all = Vec::new();
        collect(window.upcast_ref(), &mut all);
        all.iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
            .any(|label| label.text() == text)
    };
    let question = |name: &str| {
        enter_on(&window, name);
        let found = RefCell::new(None);
        pump_until(&format!("the question about {name}"), &|| {
            if let Some(dialog) = seam::take_dialog() {
                *found.borrow_mut() = Some(dialog);
            }
            found.borrow().is_some()
        });
        assert!(seam::peek_opened().is_empty(), "{name} opened unasked");
        found.into_inner().unwrap()
    };
    let may_stop =
        |dialog: &crate::dialogs::question_dialog::QuestionDialog| dialog.extra_child().is_some();
    let opens_at_once = |name: &str| {
        enter_on(&window, name);
        pump_until(&format!("{name} to open"), &|| {
            !seam::peek_opened().is_empty()
        });
        assert!(seam::take_dialog().is_none(), "{name} was asked about");
        seam::take_opened().remove(0)
    };

    for name in ["notes.txt", "paper.pdf"] {
        let path = opens_at_once(name);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0, "{name} is {mode:o}");
    }
    pump_until("the toast", &|| {
        shown("Opened a copy. Changes are not saved back to the archive.")
    });

    // The content does not agree with the name: asked after unpacking.
    let dialog = question("fake.jpg");
    assert!(may_stop(&dialog));
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    answer(&dialog, "cancel");
    assert_eq!(seam::take_opened(), Vec::<PathBuf>::new());

    for confirm in [true, false] {
        window
            .save_config_setting("archives.confirm_open", &confirm)
            .unwrap();
        // By name (before unpacking) and by content (after it).
        for name in ["run.sh", "tool", "hidden.txt"] {
            if confirm && name == "tool" {
                // Unknown by name: asked before, as any file.
                continue;
            }
            let dialog = question(name);
            assert!(!may_stop(&dialog), "{name}, question on: {confirm}");
            assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
            answer(&dialog, "cancel");
            assert_eq!(seam::take_opened(), Vec::<PathBuf>::new(), "{name}");
        }
    }
    opens_at_once("fake.jpg");

    // Yes opens the program that was asked about.
    let dialog = question("run.sh");
    answer(&dialog, "open");
    pump_until("the program's open", &|| !seam::peek_opened().is_empty());

    window.close();
    crate::archives::archive_open::remove_own_root();
    let _ = std::fs::remove_dir_all(&directory);
}

//! GUI tests of addresses typed in the path bar that are not plain folders:
//! places inside archives, the trash, mounted servers and shares that do not
//! answer. Each test is ignored and must run in its own process on an isolated
//! X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::typed_path::{TEST_MOUNTED, TEST_SILENT};
use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: adw::Application,
    root: PathBuf,
    work: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let work = root.join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 700);
        window.present();
        let harness = Self {
            window,
            _app: app,
            root,
            work,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.press(&[]);
        harness.wait("window active", &|| harness.window.is_active());
        harness.shows(&Location::local(&harness.work));
        harness
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: at {:?}, entry {:?}",
                self.window.location(Side::Left),
                self.window.path_entry().text(),
            );
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    fn shows(&self, location: &Location) {
        self.wait(&format!("{location:?}"), &|| {
            self.window.location(Side::Left) == *location
                && self.window.with_active_tab(Side::Left, |tab| {
                    matches!(tab.load, LoadState::Loaded { .. })
                })
        });
    }

    /// Ctrl+L, the text, Enter.
    fn enter(&self, text: &str) {
        self.window.edit_path();
        let entry = self.window.path_entry();
        entry.set_text(text);
        entry.emit_activate();
    }

    fn cursor(&self) -> Option<String> {
        self.window.with_active_tab(Side::Left, |tab| {
            tab.cursor
                .as_ref()
                .map(|key| key.name.to_string_lossy().into_owned())
        })
    }

    /// The line under the left path bar, while it shows.
    fn notice(&self) -> Option<String> {
        let mut stack = vec![
            self.window
                .panel(Side::Left)
                .clone()
                .upcast::<gtk::Widget>(),
        ];
        while let Some(widget) = stack.pop() {
            if widget.widget_name() == "path-wait" {
                let label = widget.downcast::<gtk::Label>().unwrap();
                return label.is_visible().then(|| label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
        }
        None
    }

    fn zip(&self, name: &str, members: &[&str]) -> PathBuf {
        let source = self.root.join("source");
        let _ = std::fs::remove_dir_all(&source);
        for member in members {
            let file = source.join(member);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "x").unwrap();
        }
        let archive = self.work.join(name);
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        let status = std::process::Command::new("zip")
            .current_dir(&source)
            .args(["-qr"])
            .arg(&archive)
            .arg(".")
            .status()
            .expect("zip");
        assert!(status.success());
        archive
    }
}

fn member(archive: &std::path::Path, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(archive)),
        inner: ArchivePath(inner.into()),
    }
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn an_address_inside_an_archive_is_accepted_as_it_is_shown() {
    let h = Harness::new("address-archive");
    let zip = h.zip("a.zip", &["dir/f.txt", "top.txt"]);
    let awkward = h.zip("wow!/100%.zip", &["a!b/c%20d/g.txt"]);
    for location in [
        member(&zip, "dir"),
        member(&zip, ""),
        member(&awkward, "a!b/c%20d"),
    ] {
        h.enter(&h.work.join("sub").display().to_string());
        h.shows(&Location::local(h.work.join("sub")));
        // What the path bar shows there is what it accepts from outside.
        let shown = location.to_string();
        h.enter(&shown);
        h.shows(&location);
        assert_eq!(h.window.path_entry().text(), shown);
        assert!(!h.window.path_entry().has_css_class("error"));
    }
    // A file: its folder, with the cursor on it.
    h.enter(&h.work.join("sub").display().to_string());
    h.shows(&Location::local(h.work.join("sub")));
    h.enter(&format!("\"{}!dir/f.txt\"", zip.display()));
    h.shows(&member(&zip, "dir"));
    h.wait("cursor", &|| h.cursor().as_deref() == Some("f.txt"));
    // Nothing of that name inside.
    h.enter(&format!("{}!missing", zip.display()));
    h.wait("error", &|| h.window.path_entry().has_css_class("error"));
    assert_eq!(h.window.location(Side::Left), member(&zip, "dir"));
    // A path relative to the folder shown.
    h.enter(&h.work.display().to_string());
    h.shows(&Location::local(&h.work));
    h.enter("a.zip!dir");
    h.shows(&member(&zip, "dir"));
}

/// An edit left for something else does not stay shown as if it were the
/// location; the field's own menu and another window keep it.
#[test]
#[ignore = "GTK can be initialised only once per process"]
fn an_unfinished_address_is_dropped_when_the_focus_leaves_the_field() {
    let harness = Harness::new("leftedit");
    let here = harness.work.display().to_string();
    let typed = format!("{here}/su");
    let entry = harness.window.path_entry();
    let type_it = || {
        harness.window.edit_path();
        entry.set_text(&typed);
        Harness::pump(Duration::from_millis(300));
    };
    type_it();

    // The right-click menu of the field.
    let text = entry.first_child().expect("the text of the entry");
    text.activate_action("menu.popup", None).unwrap();
    Harness::pump(Duration::from_millis(300));
    assert_eq!(entry.text(), typed);
    harness.press(&["Escape"]);
    assert_eq!(entry.text(), typed);

    // Another window takes the keyboard.
    let other = gtk::Window::new();
    let field = gtk::Entry::new();
    other.set_child(Some(&field));
    other.present();
    field.grab_focus();
    harness.wait("the other window active", &|| !harness.window.is_active());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(entry.text(), typed);
    other.destroy();
    harness.window.present();
    harness.press(&[]);
    harness.wait("window active", &|| harness.window.is_active());
    assert_eq!(entry.text(), typed);

    harness.window.panel(Side::Left).view().grab_focus();
    harness.wait("the location again", &|| entry.text() == here);
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn the_trash_has_an_address() {
    let h = Harness::new("address-trash");
    h.enter("trash:///");
    h.wait("trash", &|| {
        h.window.location(Side::Left) == lcmd_core::trash::root()
    });
    assert!(!h.window.path_entry().has_css_class("error"));
    assert_eq!(h.window.path_entry().text(), "Trash");
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn a_mounted_server_opens_without_the_connect_dialog() {
    let h = Harness::new("address-mounted");
    TEST_MOUNTED.with_borrow_mut(|roots| roots.push("sftp://mounted.invalid".to_owned()));
    for typed in [
        "sftp://mounted.invalid/dir",
        "sftp://mounted.invalid/other/",
    ] {
        h.enter(typed);
        let expected = Location::Remote {
            uri: lcmd_gio::file_for_uri(typed).uri().to_string(),
        };
        h.wait("the server's folder", &|| {
            h.window.location(Side::Left) == expected
        });
        Harness::pump(Duration::from_millis(200));
        assert!(h.window.visible_dialog().is_none(), "no dialog");
    }
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn waiting_for_a_silent_share_is_said_and_escape_stops_it() {
    let h = Harness::new("address-silent");
    let share = h.work.join("sub");
    let here = Location::local(&h.work);
    let shown = h.window.path_entry().text();
    let silence = |on: bool| *TEST_SILENT.lock().unwrap() = on.then(|| share.clone());
    let typed = share.display().to_string();
    for from_list in [false, true] {
        silence(true);
        let start = Instant::now();
        h.enter(&typed);
        // The main thread is free.
        assert!(start.elapsed() < Duration::from_secs(2));
        h.wait("notice", &|| h.notice().is_some());
        let notice = h.notice().unwrap();
        assert!(
            notice.contains(&typed) && notice.contains("Esc"),
            "{notice}"
        );
        if !from_list {
            screenshot("path-wait-light");
            let style = adw::StyleManager::default();
            style.set_color_scheme(adw::ColorScheme::ForceDark);
            screenshot("path-wait-dark");
            style.set_color_scheme(adw::ColorScheme::ForceLight);
        }
        if from_list {
            h.window.focus_active_panel();
            Harness::pump(Duration::from_millis(100));
        }
        h.press(&["Escape"]);
        h.wait("notice gone", &|| h.notice().is_none());
        assert_eq!(h.window.path_entry().text(), shown);
        silence(false);
        // The late answer changes nothing.
        Harness::pump(Duration::from_millis(500));
        assert_eq!(h.window.location(Side::Left), here);
    }
    // An answer that comes late without Esc is followed, and the line goes.
    silence(true);
    h.enter(&typed);
    h.wait("notice", &|| h.notice().is_some());
    silence(false);
    h.shows(&Location::local(&share));
    assert_eq!(h.notice(), None);
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn an_admin_address_is_looked_up_off_the_main_thread() {
    let h = Harness::new("address-admin-silent");
    crate::elevate::set_available_for_test(true);
    crate::elevate::set_mount_result_for_test(Err("refused".to_owned()));
    let share = h.work.join("sub");
    let silence = |on: bool| *TEST_SILENT.lock().unwrap() = on.then(|| share.clone());
    silence(true);
    let start = Instant::now();
    h.enter(&format!("admin://{}", share.display()));
    assert!(start.elapsed() < Duration::from_secs(2));
    h.wait("notice", &|| h.notice().is_some());
    assert_eq!(crate::elevate::mounts_for_test(), 0, "not looked up yet");
    silence(false);
    h.wait("mount asked", &|| crate::elevate::mounts_for_test() == 1);
    assert_eq!(h.notice(), None);
}

/// Why a typed path was not opened is said in the line below the field, also
/// to a screen reader, and goes away as soon as typing goes on.
#[test]
#[ignore = "GTK can be initialised only once per process"]
fn a_typed_path_that_is_not_opened_says_why_below_the_field() {
    use std::os::unix::fs::PermissionsExt as _;
    let h = Harness::new("address-reason");
    let locked = h.work.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let shown = h.window.path_entry();
    let cases = [
        (h.work.join("missing"), "The file or folder was not found."),
        (locked.clone(), "You do not have permission to do this."),
        (
            locked.join("file.txt"),
            "You do not have permission to do this.",
        ),
    ];
    for (path, reason) in cases {
        crate::a11y::take_announcements();
        h.enter(&path.display().to_string());
        h.wait("the reason", &|| h.notice().as_deref() == Some(reason));
        assert!(shown.has_css_class("error"));
        assert!(
            crate::a11y::take_announcements().contains(&reason.to_owned()),
            "{reason}"
        );
        if reason.starts_with("The file") {
            screenshot("path-reason-light");
            let style = adw::StyleManager::default();
            style.set_color_scheme(adw::ColorScheme::ForceDark);
            screenshot("path-reason-dark");
            style.set_color_scheme(adw::ColorScheme::ForceLight);
        }
        // Typing goes on: the line and the mark go.
        shown.set_text(&format!("{}x", shown.text()));
        assert_eq!(h.notice(), None);
        assert!(!shown.has_css_class("error"));
    }
    // Esc takes it away, too.
    h.enter(&h.work.join("missing").display().to_string());
    h.wait("the reason", &|| h.notice().is_some());
    h.press(&["Escape"]);
    assert_eq!(h.notice(), None);
    assert!(!shown.has_css_class("error"));

    // A share that does not answer: waited for, then the reason.
    let silent = h.work.join("share");
    *TEST_SILENT.lock().unwrap() = Some(silent.clone());
    h.enter(&silent.display().to_string());
    h.wait("the waiting line", &|| {
        h.notice().is_some_and(|text| text.contains("Esc"))
    });
    *TEST_SILENT.lock().unwrap() = None;
    h.wait("the reason", &|| {
        h.notice().as_deref() == Some("The file or folder was not found.")
    });
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
}

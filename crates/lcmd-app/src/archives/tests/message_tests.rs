//! GUI test of e-mail messages: Enter on a message in a mail server's folder (no
//! extension) opens it like a folder, F3 shows its text with the right letters, writing
//! commands are off, F5 copies an attachment out, and the message stays as it was. The
//! same for a message saved by Outlook, with another one attached to it.
//! Ignored: run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

#[path = "../../../../lcmd-formats/tests/support/outlook_builder.rs"]
pub(crate) mod outlook_builder;

/// Without the size and marks that make a name a message by itself.
const NAME: &str = "1700000000.M1P2.host";
const MESSAGE: &[u8] = b"Return-Path: <ann@example.org>\r\n\
Subject: Picture\r\n\
Content-Type: multipart/mixed; boundary=b\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain; charset=iso-8859-2\r\n\
\r\n\
Za\xbf\xf3\xb3\xe6\r\n\
--b\r\n\
Content-Type: image/png; name=\"=?utf-8?q?=C5=BC=C3=B3=C5=82w?=.png\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--b--\r\n";

struct Harness {
    window: LcmdWindow,
    message: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// `files`: what is in the folder of the left panel, the message first.
    fn new(id: &str, files: &[(&str, &[u8])]) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        let folder = left.join("cur");
        std::fs::create_dir_all(&folder).unwrap();
        for (name, contents) in files {
            std::fs::write(folder.join(name), contents).unwrap();
        }
        let first = files[0].0;
        let message = folder.join(first);
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&folder), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            message,
            right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("left listing", &|| {
            harness
                .window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == first)
        });
        harness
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

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Real XTEST keys.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn at(&self, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(&self.message)),
            inner: ArchivePath(inner.into()),
        }
    }

    fn loaded(&self, location: &Location) -> bool {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.location == *location && matches!(tab.load, LoadState::Loaded { .. })
    }

    /// The names in the left panel, sorted.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The entry called `name` in the left panel.
    fn entry(&self, name: &str) -> std::sync::Arc<lcmd_core::Entry> {
        let entries = self.window.panel(Side::Left).entries();
        entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap()
            .clone()
    }

    /// Enter on the row `name` of the left panel.
    fn enter(&self, name: &str) {
        self.select(name);
        self.window.panel(Side::Left).view().grab_focus();
        self.press(&["Return"]);
    }

    /// Puts the cursor of the left panel on the row called `name`.
    fn select(&self, name: &str) {
        let panel = self.window.panel(Side::Left);
        self.wait(name, &|| {
            (0..panel.selection().n_items()).any(|index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        });
        let row = (0..panel.selection().n_items())
            .find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
            .unwrap();
        panel.selection().set_selected(row);
        Self::pump(Duration::from_millis(100));
    }

    fn enabled(&self, action: &str) -> bool {
        self.window
            .lookup_action(action)
            .unwrap_or_else(|| panic!("no action {action}"))
            .is_enabled()
    }
}

impl Harness {
    /// F5 on the row `name` of the left panel, confirmed: waits for the copy in
    /// the right panel to hold `expected`.
    fn copy_out(&self, name: &str, expected: &[u8]) {
        self.select(name);
        self.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(200));
        self.press(&["F5"]);
        self.wait("copy dialog", &|| self.window.operations().test_has_form());
        Self::pump(Duration::from_millis(500));
        self.press(&["Return"]);
        let copied = self.right.join(name);
        self.wait(name, &|| {
            std::fs::read(&copied).is_ok_and(|data| data == expected)
        });
    }
}

/// The text shown by the inline viewer.
fn viewer_text(harness: &Harness) -> String {
    if !crate::viewer::viewer_integration::inline_viewer_active(&harness.window) {
        return String::new();
    }
    let mut all = vec![harness.window.clone().upcast::<gtk::Widget>()];
    let mut index = 0;
    while index < all.len() {
        let mut child = all[index].first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            all.push(current);
        }
        index += 1;
    }
    let mut texts: Vec<String> = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::TextView>())
        .map(|view| {
            let buffer = view.buffer();
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string()
        })
        .collect();
    // The text of the full viewer is the rows of a list.
    for list in all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::ListView>())
    {
        if let Some(model) = list.model() {
            texts.extend(
                (0..model.n_items())
                    .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
                    .map(|row| row.string().to_string()),
            );
        }
    }
    texts.concat()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn messages_of_a_mail_server_open_like_folders() {
    let harness = Harness::new("message", &[(NAME, MESSAGE)]);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.enter(NAME);
    harness.wait("the message", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), ["headers.txt", "message.txt", "żółw.png"]);
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside a message");
    }
    assert!(harness.enabled("copy"));

    harness.copy_out("żółw.png", b"\x89PNG\r\n\x1a\n");

    harness.select("message.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    harness.press(&["F3"]);
    harness.wait("the text", &|| viewer_text(&harness).contains("Zażółć"));
    assert_eq!(std::fs::read(&harness.message).unwrap(), MESSAGE);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn messages_of_outlook_open_like_folders() {
    const INNER: &str = "Re_ inner.msg";
    let data = outlook_builder::message()
        .attachment(
            outlook_builder::Mapi::default()
                .text(0x3707, "text.msg")
                .binary(0x3701, b"only text"),
        )
        .file();
    let harness = Harness::new(
        "outlook",
        &[("Offer.msg", &data), ("text.msg", b"only text")],
    );
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    // Another program's file is no archive.
    assert!(!harness.window.opens_as_archive(&harness.entry("text.msg")));

    harness.enter("Offer.msg");
    harness.wait("the message", &|| harness.loaded(&harness.at("")));
    let mut expected = outlook_builder::NAMES.to_vec();
    expected.push("text.msg");
    expected.sort_unstable();
    assert_eq!(harness.names(), expected);
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside a message");
    }
    // A file in it that is only named like a message is not browsed.
    harness
        .window
        .probe_remote_archive(harness.entry("text.msg"), false);
    Harness::pump(Duration::from_millis(600));
    assert!(harness.loaded(&harness.at("")));

    harness.enter(INNER);
    let inner = Location::Archive {
        container: Box::new(harness.at(INNER)),
        inner: ArchivePath("".into()),
    };
    harness.wait("the attached message", &|| harness.loaded(&inner));
    assert_eq!(harness.names(), ["deep.bin", "headers.txt", "message.txt"]);
    harness.copy_out("deep.bin", &[7; 9000]);
    assert_eq!(std::fs::read(&harness.message).unwrap(), data);
}

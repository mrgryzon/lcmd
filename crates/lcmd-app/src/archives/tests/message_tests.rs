//! GUI test of e-mail messages. Ctrl+PgDn on a message in a mail server's folder (no
//! extension) opens it like a folder, F3 shows its text with the right letters, writing
//! commands are off, F5 copies an attachment out, and the message stays as it was. The
//! same for a message saved by Outlook, with another one attached to it. Enter gives
//! every kind of message to the default application (a double of it), also in a ZIP
//! archive, in another message and on a `file://` location; Right opens them like
//! folders.
//! Ignored: run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use std::{
    borrow::Cow,
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::archive::{
    ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
};
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::archives::archive_open::seam as archive_seam;
use crate::panel::interactions::launch_seam;
use crate::tests::patience::PATIENCE;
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

pub(super) struct Harness {
    pub(super) window: LcmdWindow,
    pub(super) message: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// `files`: what is in the folder of the left panel, the message first.
    pub(super) fn new(id: &str, files: &[(&str, &[u8])]) -> Self {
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

    pub(super) fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}, at {} with {:?}",
                self.location(),
                self.names()
            );
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Real XTEST keys.
    pub(super) fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    pub(super) fn at(&self, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(&self.message)),
            inner: ArchivePath(inner.into()),
        }
    }

    pub(super) fn loaded(&self, location: &Location) -> bool {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.location == *location && matches!(tab.load, LoadState::Loaded { .. })
    }

    /// The names in the left panel, sorted.
    pub(super) fn names(&self) -> Vec<String> {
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
    pub(super) fn entry(&self, name: &str) -> std::sync::Arc<lcmd_core::Entry> {
        let entries = self.window.panel(Side::Left).entries();
        entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap()
            .clone()
    }

    /// Enter on the row `name` of the left panel.
    pub(super) fn enter(&self, name: &str) {
        self.key(name, "Return");
    }

    /// Ctrl+PgDn ("Browse inside") on the row `name` of the left panel.
    pub(super) fn browse(&self, name: &str) {
        self.key(name, "Control_L+Page_Down");
    }

    /// `key` with the cursor of the left panel on the row `name`.
    pub(super) fn key(&self, name: &str, key: &str) {
        self.select(name);
        self.window.panel(Side::Left).view().grab_focus();
        self.window.panel(Side::Left).focus_cursor_row();
        Self::pump(Duration::from_millis(200));
        self.press(&[key]);
    }

    pub(super) fn location(&self) -> Location {
        self.window.location(Side::Left)
    }

    /// Shows `location` in the left panel and waits for the row `name`.
    pub(super) fn go(&self, location: &Location, name: &str) {
        self.window.dispatch(Msg::Navigate(location.clone()));
        self.wait(name, &|| {
            self.loaded(location) && self.names().iter().any(|found| found == name)
        });
    }

    /// Enter on `name` gives a file of that name to the default application and
    /// the panel stays where it is.
    pub(super) fn enter_launches(&self, name: &str) {
        let location = self.location();
        given_away();
        self.enter(name);
        let launched = RefCell::new(Vec::new());
        self.wait(name, &|| {
            launched.borrow_mut().extend(given_away());
            !launched.borrow().is_empty()
        });
        assert_eq!(launched.into_inner(), [name]);
        assert_eq!(self.location(), location, "{name} stays a file");
    }

    /// Enter on the member `name` of an archive: the question, and then the
    /// temporary copy goes to the default application.
    pub(super) fn enter_opens_a_copy(&self, name: &str) {
        let location = self.location();
        archive_seam::take_opened();
        self.enter(name);
        self.wait(name, &|| {
            if let Some(dialog) = archive_seam::take_dialog() {
                dialog.respond("open");
            }
            !archive_seam::peek_opened().is_empty()
        });
        let opened = archive_seam::take_opened();
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(opened[0].file_name().unwrap(), name);
        assert_eq!(self.location(), location, "{name} stays a file");
    }

    /// Right on `name` opens it like a folder, Left leaves it.
    fn right_opens(&self, name: &str) {
        let location = self.location();
        let container = self.entry(name).location.clone();
        self.key(name, "Right");
        let what = format!("Right on {name}");
        let root = Location::Archive {
            container: Box::new(container),
            inner: ArchivePath("".into()),
        };
        self.wait(&what, &|| {
            self.loaded(&root) && self.names().iter().any(|name| name == "headers.txt")
        });
        self.window.panel(Side::Left).view().grab_focus();
        self.press(&["Left"]);
        self.wait("back", &|| {
            self.loaded(&location) && self.names().iter().any(|found| found == name)
        });
    }

    /// Right on `name` does nothing: it is no message.
    fn right_does_nothing(&self, name: &str) {
        let location = self.location();
        self.key(name, "Right");
        Self::pump(Duration::from_millis(600));
        assert_eq!(self.location(), location, "{name} is not browsed");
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

    pub(super) fn enabled(&self, action: &str) -> bool {
        self.window
            .lookup_action(action)
            .unwrap_or_else(|| panic!("no action {action}"))
            .is_enabled()
    }
}

impl Harness {
    /// F5 on the row `name` of the left panel, confirmed: waits for the copy in
    /// the right panel to hold `expected`.
    pub(super) fn copy_out(&self, name: &str, expected: &[u8]) {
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

/// The names of the files given to another program since the last call: on
/// Windows local files go to the shell.
fn given_away() -> Vec<String> {
    let shell = launch_seam::take_shell_opened()
        .into_iter()
        .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()));
    // A file of a server is given away by its URI, where `;` is escaped.
    launch_seam::take_launched()
        .into_iter()
        .map(|name| {
            glib::uri_unescape_string(&name, None::<&str>).map_or(name, |plain| plain.to_string())
        })
        .chain(shell)
        .collect()
}

/// The text shown by the inline viewer.
pub(super) fn viewer_text(harness: &Harness) -> String {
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
    harness.browse(NAME);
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

    harness.browse("Offer.msg");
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

    // Enter on an attached message opens a copy of it, as for any member.
    harness.enter_opens_a_copy(INNER);
    harness.browse(INNER);
    let inner = Location::Archive {
        container: Box::new(harness.at(INNER)),
        inner: ArchivePath("".into()),
    };
    harness.wait("the attached message", &|| harness.loaded(&inner));
    assert_eq!(harness.names(), ["deep.bin", "headers.txt", "message.txt"]);
    harness.copy_out("deep.bin", &[7; 9000]);
    assert_eq!(std::fs::read(&harness.message).unwrap(), data);
}

/// A name only a message in a Maildir has, by its flags. A Windows name has no
/// colon: programs there write another character.
const MARKED: &str = if cfg!(windows) {
    "1700000001.M2P3.host;2,S"
} else {
    "1700000001.M2P3.host:2,S"
};

/// One message of each kind, and `text.msg`, which is none, all in a folder `cur`.
fn messages() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (NAME, MESSAGE.to_vec()),
        (MARKED, MESSAGE.to_vec()),
        ("mail.eml", MESSAGE.to_vec()),
        ("Offer.msg", outlook_builder::message().file()),
        ("Form.oft", outlook_builder::message().file()),
        ("text.msg", b"only text".to_vec()),
    ]
}

/// The harness with [`messages`], a ZIP archive `box.zip` that holds them in a
/// folder `cur`, and the archive folder of that.
fn kinds(id: &str) -> (Harness, Location) {
    let messages = messages();
    let files: Vec<(&str, &[u8])> = messages
        .iter()
        .map(|(name, data)| (*name, data.as_slice()))
        .collect();
    let harness = Harness::new(id, &files);
    let zip = harness.message.parent().unwrap().join("box.zip");
    let members: Vec<(String, Vec<u8>)> = messages
        .iter()
        .map(|(name, data)| (format!("cur/{name}"), data.clone()))
        .collect();
    let members: Vec<(&str, Vec<u8>)> = members
        .iter()
        .map(|(name, data)| (name.as_str(), data.clone()))
        .collect();
    crate::tests::test_input::write_zip(&zip, &members);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::Refresh);
    harness.wait("box.zip", &|| {
        harness.names().iter().any(|name| name == "box.zip")
    });
    let inside = Location::Archive {
        container: Box::new(Location::local(&zip)),
        inner: ArchivePath("cur".into()),
    };
    (harness, inside)
}

/// The folder of the messages as a location of a server: `file://`.
pub(super) fn served(harness: &Harness) -> Location {
    let folder = harness.message.parent().unwrap();
    Location::Remote {
        uri: gio::File::for_path(folder).uri().into(),
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn enter_gives_every_kind_of_message_to_the_default_application() {
    let (harness, inside) = kinds("messageenter");
    let kinds: Vec<&str> = messages().iter().map(|(name, _)| *name).collect();
    assert!(harness.window.config_snapshot().archives.enter_to_browse);
    for name in &kinds {
        harness.enter_launches(name);
    }
    harness.go(&served(&harness), "mail.eml");
    for name in &kinds {
        harness.enter_launches(name);
    }
    harness.go(&inside, "mail.eml");
    for name in &kinds {
        harness.enter_opens_a_copy(name);
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_and_browse_inside_open_every_kind_of_message() {
    let (harness, inside) = kinds("messageright");
    let folder = harness.location();
    for location in [folder, served(&harness), inside] {
        harness.go(&location, "mail.eml");
        for name in [NAME, MARKED, "mail.eml", "Offer.msg", "Form.oft"] {
            harness.right_opens(name);
            let root = Location::Archive {
                container: Box::new(harness.entry(name).location.clone()),
                inner: ArchivePath("".into()),
            };
            harness.browse(name);
            harness.wait(&format!("Ctrl+PgDn on {name}"), &|| harness.loaded(&root));
            harness.go(&location, name);
        }
        harness.right_does_nothing("text.msg");
    }
}

/// An archive type of a plugin for `.eml`, asked after lcmd's own.
struct Mail;

impl ArchiveFormat for Mail {
    fn kind(&self) -> lcmd_core::FsKind {
        lcmd_core::FsKind::from_static("plugin/test/eml")
    }

    fn label(&self) -> Cow<'static, str> {
        "Mail".into()
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".eml"])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.has_suffix(".eml")
    }

    fn is_plugin(&self) -> bool {
        true
    }

    fn index(
        &self,
        _: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), lcmd_core::VfsError> {
        builder.add(b"member.txt", Member::file(0), 0)
    }

    fn open_member(
        &self,
        _: ArchiveInput<'_>,
        _: &Member,
        _: &OpenContext<'_>,
    ) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        Ok(Box::new(std::io::empty()))
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn enter_browses_a_message_a_plugin_has_an_archive_type_for() {
    let harness = Harness::new("messageplugin", &[("mail.eml", MESSAGE)]);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.enter_launches("mail.eml");
    harness
        .window
        .registry()
        .set_plugin_formats(vec![Arc::new(Mail)]);
    harness.enter("mail.eml");
    // Read by lcmd itself: the types of plugins come after its own.
    harness.wait("the message", &|| harness.loaded(&harness.at("")));
    assert!(harness.names().iter().any(|name| name == "message.txt"));
}

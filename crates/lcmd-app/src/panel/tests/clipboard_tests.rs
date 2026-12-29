//! GUI tests of copy, cut, paste and drag for archive members and files on a
//! server, within lcmd. The server is a `file://` URI, which GIO serves like
//! any remote scheme. Ignored: each must run in its own process on an isolated
//! X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::gdk::{DragAction, ModifierType};
use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::AdwDialogExt;

use crate::archives::gui_tests::vdisk_tests::fat_builder;
use crate::panel::interactions::Interactions;
use crate::window::{LcmdWindow, WindowOptions};

const COPIED_ONE: &str = "Copied 1 item. It can be pasted only in lcmd";

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
    server: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// `left` (local files and `test.zip`) and `right` (empty, `other.zip`,
    /// `card.img`) in the panels; `server` is only reached through its URI.
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (left, right, server) = (root.join("left"), root.join("right"), root.join("server"));
        for folder in [&left, &right, &server.join("sub"), &root.join("config")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(left.join("local.txt"), "local").unwrap();
        std::fs::write(server.join("remote.txt"), "remote").unwrap();
        crate::tests::test_input::write_zip(&left.join("test.zip"), &[("guide.txt", "guide")]);
        crate::tests::test_input::write_zip(&right.join("other.zip"), &[("old.txt", "old")]);
        let card = fat_builder::FatBuilder::floppy()
            .file("README.TXT", b"readme")
            .build()
            .bytes;
        std::fs::write(right.join("card.img"), card).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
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
            root,
            left,
            right,
            server,
            _app: app,
        };
        harness.listed(Side::Left, "local.txt");
        harness.listed(Side::Right, "other.zip");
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
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; toasts {:?}",
                self.toasts()
            );
            Self::pump(Duration::from_millis(10));
        }
    }

    fn idle(&self) {
        Self::pump(Duration::from_millis(300));
        self.wait("jobs done", &|| self.window.operations().test_jobs_idle());
        Self::pump(Duration::from_millis(300));
    }

    fn listed(&self, side: Side, name: &str) {
        self.wait(name, &|| {
            self.window.panel_fs_info(side).is_some()
                && self
                    .window
                    .panel(side)
                    .entries()
                    .iter()
                    .any(|entry| entry.name == name)
        });
    }

    fn show(&self, side: Side, location: Location, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.window.dispatch(Msg::Navigate(location));
        self.listed(side, name);
    }

    fn uri(path: &Path) -> Location {
        Location::Remote {
            uri: gio::File::for_path(path).uri().to_string(),
        }
    }

    fn inside(archive: &Path) -> Location {
        Self::member(archive, "")
    }

    fn member(archive: &Path, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(archive)),
            inner: ArchivePath(inner.into()),
        }
    }

    /// The content of the archive member `inner`, or why it cannot be read.
    fn content(&self, archive: &Path, inner: &str) -> String {
        let location = Self::member(archive, inner);
        let vfs = self.window.registry().resolve(&location);
        let mut content = String::new();
        match lcmd_core::Vfs::open_read(vfs.as_ref(), &location) {
            Ok(mut reader) => {
                std::io::Read::read_to_string(&mut reader, &mut content).unwrap();
            }
            Err(error) => content = error.to_string(),
        }
        content
    }

    /// Puts the cursor on `name` of the active side's panel.
    fn cursor(&self, side: Side, name: &str) {
        self.listed(side, name);
        self.window.dispatch(Msg::SwitchActiveTo(side));
        let entry = self
            .window
            .panel(side)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.location.clone())
            .unwrap();
        self.window.panel(side).select_location(&entry);
        self.window.panel(side).focus_list();
        Self::pump(Duration::from_millis(200));
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
        Self::pump(Duration::from_millis(200));
    }

    fn paste_in(&self, side: Side) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        Self::pump(Duration::from_millis(200));
        self.activate("clipboard-paste");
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

    fn drag(&self, source: Side, target: Side, modifiers: ModifierType) {
        self.start_drag(source, target, modifiers);
        self.idle();
    }

    /// [`Self::drag`] of something the job asks about.
    fn start_drag(&self, source: Side, target: Side, modifiers: ModifierType) {
        let interactions = self.window.interactions();
        assert!(interactions.test_drag_and_drop(source, interactions, target, modifiers));
    }

    /// A drag on Wayland, for which the compositor selected `action`.
    fn drag_selected(&self, source: Side, target: Side, action: DragAction) {
        let interactions = self.window.interactions();
        assert!(interactions.test_drag_and_drop_selected(source, interactions, target, action));
        self.idle();
    }

    fn toasts(&self) -> Vec<String> {
        fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        collect(self.window.upcast_ref(), false, &mut found);
        found
    }

    fn toast_with(&self, what: &str) {
        self.wait(what, &|| {
            self.toasts().iter().any(|toast| toast.contains(what))
        });
    }

    fn question(&self, response: &str) {
        self.answer(response);
        self.idle();
    }

    /// Answers the question of a job without waiting for the job to end.
    fn answer(&self, response: &str) {
        self.wait("question", &|| {
            self.window.operations().test_question().is_some()
        });
        let question = self.window.operations().test_question().unwrap();
        question.emit_by_name::<()>("response", &[&response]);
        question.close();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| format!("{error}"))
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_copy_in_a_zip_replaces_the_older_clipboard_and_pastes() {
    let h = Harness::new("clipzip");
    h.cursor(Side::Left, "local.txt");
    h.press(&["Control_L+c"]);
    h.show(
        Side::Left,
        Harness::inside(&h.left.join("test.zip")),
        "guide.txt",
    );
    h.cursor(Side::Left, "guide.txt");
    h.press(&["Control_L+c"]);
    h.toast_with(COPIED_ONE);
    let formats = gtk::gdk::Display::default().unwrap().clipboard().formats();
    assert!(formats.contain_mime_type("application/x-lcmd-files"));
    for mime in [
        "text/uri-list",
        "x-special/gnome-copied-files",
        "text/plain",
    ] {
        assert!(!formats.contain_mime_type(mime), "{mime}");
    }
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    Harness::pump(Duration::from_millis(200));
    h.press(&["Control_L+v"]);
    h.wait("pasted", &|| h.right.join("guide.txt").exists());
    h.idle();
    assert_eq!(read(&h.right.join("guide.txt")), "guide");
    assert!(
        !h.right.join("local.txt").exists(),
        "the older copy is gone"
    );

    // Ctrl+X in the ZIP is refused with the reason, as F6 is.
    h.cursor(Side::Left, "guide.txt");
    h.press(&["Control_L+x"]);
    h.toast_with("Items cannot be moved out of archives");

    // A drag copies by default; a move (Shift) is refused before any job.
    std::fs::remove_file(h.right.join("guide.txt")).unwrap();
    h.cursor(Side::Left, "guide.txt");
    h.drag(Side::Left, Side::Right, ModifierType::empty());
    h.toast_with("This item can be dropped only in lcmd");
    assert_eq!(read(&h.right.join("guide.txt")), "guide");
    std::fs::remove_file(h.right.join("guide.txt")).unwrap();
    h.drag(Side::Left, Side::Right, ModifierType::SHIFT_MASK);
    h.toast_with("Items cannot be moved out of archives");
    assert!(!h.right.join("guide.txt").exists());
    // A plain drag onto its own folder does nothing.
    h.drag(Side::Left, Side::Left, ModifierType::empty());
    assert!(h.window.operations().test_question().is_none());

    // The archive is gone by the time of the paste: the job says so.
    std::fs::remove_file(h.left.join("test.zip")).unwrap();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window
        .dispatch(Msg::Navigate(Location::local(h.server.join("sub"))));
    Harness::pump(Duration::from_millis(500));
    h.paste_in(Side::Right);
    h.toast_with("Copy failed");
    assert!(!h.server.join("sub/guide.txt").exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_archive_member_pastes_into_an_archive_that_can_be_changed() {
    let h = Harness::new("clipintoarchive");
    h.show(
        Side::Left,
        Harness::inside(&h.left.join("test.zip")),
        "guide.txt",
    );
    h.cursor(Side::Left, "guide.txt");
    h.activate("clipboard-copy");

    // Into a ZIP: refused with the reason Copy (F5) gives.
    h.show(
        Side::Right,
        Harness::inside(&h.right.join("other.zip")),
        "old.txt",
    );
    let before = std::fs::read(h.right.join("other.zip")).unwrap();
    h.press(&["Control_L+v"]);
    h.toast_with("Items cannot be copied from one archive into another");
    assert_eq!(std::fs::read(h.right.join("other.zip")).unwrap(), before);

    // Into a FAT image, which is changed in place.
    let card = Harness::inside(&h.right.join("card.img"));
    h.show(Side::Right, card, "README.TXT");
    h.paste_in(Side::Right);
    h.idle();
    h.listed(Side::Right, "guide.txt");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn files_on_a_server_are_copied_and_cut() {
    let h = Harness::new("clipserver");
    h.show(Side::Left, Harness::uri(&h.server), "remote.txt");
    h.cursor(Side::Left, "remote.txt");
    h.press(&["Control_L+c"]);
    h.toast_with(COPIED_ONE);
    h.paste_in(Side::Right);
    h.wait("copied", &|| h.right.join("remote.txt").exists());
    h.idle();
    assert!(h.server.join("remote.txt").exists());

    // Copy and paste into the same folder makes a copy, without a question.
    h.paste_in(Side::Left);
    h.wait("a copy", &|| h.server.join("remote (1).txt").exists());
    h.idle();
    assert!(h.window.operations().test_question().is_none());
    assert_eq!(read(&h.server.join("remote (1).txt")), "remote");
    assert_eq!(read(&h.server.join("remote.txt")), "remote");
    std::fs::remove_file(h.server.join("remote (1).txt")).unwrap();

    std::fs::remove_file(h.right.join("remote.txt")).unwrap();
    h.cursor(Side::Left, "remote.txt");
    h.press(&["Control_L+x"]);
    h.toast_with("Cut 1 item. It can be pasted only in lcmd");
    // A cut pasted where the file is does nothing, and says so.
    h.paste_in(Side::Left);
    h.toast_with("1 item is already in this folder");
    h.idle();
    assert!(h.window.operations().test_question().is_none());
    assert_eq!(read(&h.server.join("remote.txt")), "remote");
    h.paste_in(Side::Right);
    h.wait("moved", &|| {
        h.right.join("remote.txt").exists() && !h.server.join("remote.txt").exists()
    });
    h.idle();
    // Pasted again, as with a local cut: the source is gone.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window
        .dispatch(Msg::Navigate(Location::local(h.server.join("sub"))));
    Harness::pump(Duration::from_millis(500));
    h.paste_in(Side::Right);
    h.toast_with("Move failed");
    assert!(!h.server.join("sub/remote.txt").exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_drag_from_a_server_copies_between_places_and_moves_within_one() {
    let h = Harness::new("clipdrag");
    h.show(Side::Left, Harness::uri(&h.server), "remote.txt");

    // To a local folder: copy, also with Ctrl; Shift moves.
    for modifiers in [ModifierType::empty(), ModifierType::CONTROL_MASK] {
        h.cursor(Side::Left, "remote.txt");
        h.drag(Side::Left, Side::Right, modifiers);
        assert_eq!(read(&h.right.join("remote.txt")), "remote");
        assert!(h.server.join("remote.txt").exists());
        std::fs::remove_file(h.right.join("remote.txt")).unwrap();
    }
    h.cursor(Side::Left, "remote.txt");
    h.drag(Side::Left, Side::Right, ModifierType::SHIFT_MASK);
    assert_eq!(read(&h.right.join("remote.txt")), "remote");
    assert!(!h.server.join("remote.txt").exists());

    // Onto its own folder: nothing happens.
    std::fs::write(h.server.join("remote.txt"), "remote").unwrap();
    h.show(Side::Right, Harness::uri(&h.server), "remote.txt");
    h.cursor(Side::Left, "remote.txt");
    h.drag(Side::Left, Side::Right, ModifierType::empty());
    assert!(h.window.operations().test_question().is_none());
    assert_eq!(read(&h.server.join("remote.txt")), "remote");

    // Within the same server: a plain drag moves, Ctrl copies.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window
        .dispatch(Msg::Navigate(Harness::uri(&h.server.join("sub"))));
    Harness::pump(Duration::from_millis(800));
    h.cursor(Side::Left, "remote.txt");
    h.drag(Side::Left, Side::Right, ModifierType::CONTROL_MASK);
    assert_eq!(read(&h.server.join("sub/remote.txt")), "remote");
    assert!(h.server.join("remote.txt").exists());
    std::fs::remove_file(h.server.join("sub/remote.txt")).unwrap();
    h.cursor(Side::Left, "remote.txt");
    h.drag(Side::Left, Side::Right, ModifierType::empty());
    assert_eq!(read(&h.server.join("sub/remote.txt")), "remote");
    assert!(!h.server.join("remote.txt").exists());
}

/// On Wayland the panel does what the compositor selected (it applies Ctrl and
/// Shift), also where a drag without keys does the other thing.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_drop_does_what_a_wayland_compositor_selected() {
    let h = Harness::new("clipwayland");
    // One file system, so a plain drag moves: Ctrl copies.
    h.cursor(Side::Left, "local.txt");
    h.drag_selected(Side::Left, Side::Right, DragAction::COPY);
    assert_eq!(read(&h.right.join("local.txt")), "local");
    assert!(h.left.join("local.txt").exists());
    std::fs::remove_file(h.right.join("local.txt")).unwrap();
    // No key.
    h.cursor(Side::Left, "local.txt");
    h.drag_selected(Side::Left, Side::Right, DragAction::MOVE);
    assert_eq!(read(&h.right.join("local.txt")), "local");
    assert!(!h.left.join("local.txt").exists());

    // Out of a ZIP a plain drag copies; Shift is refused and says why.
    h.show(
        Side::Left,
        Harness::inside(&h.left.join("test.zip")),
        "guide.txt",
    );
    h.cursor(Side::Left, "guide.txt");
    h.drag_selected(Side::Left, Side::Right, DragAction::MOVE);
    assert!(!h.right.join("guide.txt").exists());
    h.toast_with("Items cannot be moved out of archives");
    h.cursor(Side::Left, "guide.txt");
    h.drag_selected(Side::Left, Side::Right, DragAction::COPY);
    assert_eq!(read(&h.right.join("guide.txt")), "guide");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_server_entry_menu_has_the_clipboard_and_nothing_to_copy_is_said() {
    let h = Harness::new("clipmenu");
    // The cursor on "..": there is nothing to copy, and it says so.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.panel(Side::Left).focus_list();
    h.press(&["Home"]);
    h.press(&["Control_L+c"]);
    h.toast_with("Nothing to copy. The clipboard is unchanged");
    h.press(&["Control_L+x"]);
    h.toast_with("Nothing to cut. The clipboard is unchanged");

    h.show(Side::Left, Harness::uri(&h.server), "remote.txt");
    let entry = |name: &str| {
        h.window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| (**entry).clone())
            .unwrap()
    };
    let labels = |menu: &gio::Menu| {
        let mut labels = Vec::new();
        for section in 0..menu.n_items() {
            let Some(section) = menu.item_link(section, gio::MENU_LINK_SECTION) else {
                continue;
            };
            for item in 0..section.n_items() {
                if let Some(label) = section.item_attribute_value(item, "label", None) {
                    labels.push(label.str().unwrap_or_default().to_owned());
                }
            }
        }
        labels
    };
    for (name, paste) in [("remote.txt", "Paste"), ("sub", "Paste into folder")] {
        let labels = labels(&h.window.interactions().test_item_menu(&entry(name)));
        for wanted in ["Cut", "Copy", paste] {
            assert!(labels.iter().any(|l| l == wanted), "{wanted} in {labels:?}");
        }
    }
    // "Paste into folder" on a server folder.
    h.cursor(Side::Left, "remote.txt");
    h.activate("clipboard-copy");
    // Paste is offered for it.
    let menu = h
        .window
        .interactions()
        .show_context_menu(Side::Left, None, (10.0, 10.0))
        .expect("folder menu");
    let paste = h.window.lookup_action("clipboard-paste").unwrap();
    assert!(paste.is_enabled());
    menu.popdown();
    Harness::pump(Duration::from_millis(300));
    h.cursor(Side::Left, "sub");
    h.activate("context-paste-folder");
    h.idle();
    assert_eq!(read(&h.server.join("sub/remote.txt")), "remote");
}

/// Paste and drop into an archive that is rewritten as a whole do what Copy
/// (F5) into it does.
fn paste_and_drop_into(id: &str, name: &str) {
    let h = Harness::new(id);
    let archive = h.right.join(name);
    let members = [("old.txt", "old"), ("sub/keep.txt", "keep")];
    if Path::new(name).extension().is_some_and(|ext| ext == "tar") {
        crate::tests::test_input::write_tar(&archive, &members);
    } else {
        crate::tests::test_input::write_zip(&archive, &members);
    }
    std::fs::write(h.left.join("old.txt"), "new").unwrap();
    std::fs::write(h.left.join("dropped.txt"), "dropped").unwrap();
    h.show(Side::Right, Harness::inside(&archive), "old.txt");

    // A local file, pasted and dropped.
    h.cursor(Side::Left, "local.txt");
    h.press(&["Control_L+c"]);
    h.paste_in(Side::Right);
    h.idle();
    h.listed(Side::Right, "local.txt");
    assert_eq!(h.content(&archive, "local.txt"), "local");
    h.cursor(Side::Left, "dropped.txt");
    h.drag(Side::Left, Side::Right, ModifierType::empty());
    h.listed(Side::Right, "dropped.txt");
    assert_eq!(h.content(&archive, "dropped.txt"), "dropped");

    // A member of the same name is asked about; Skip leaves the archive alone.
    let before = std::fs::read(&archive).unwrap();
    h.cursor(Side::Left, "old.txt");
    h.activate("clipboard-copy");
    h.paste_in(Side::Right);
    h.question("skip");
    assert_eq!(std::fs::read(&archive).unwrap(), before);
    h.cursor(Side::Left, "old.txt");
    h.start_drag(Side::Left, Side::Right, ModifierType::empty());
    h.question("rename");
    assert_eq!(h.content(&archive, "old.txt"), "old");
    assert_eq!(h.content(&archive, "old (1).txt"), "new");
    h.paste_in(Side::Right);
    h.question("overwrite");
    assert_eq!(h.content(&archive, "old.txt"), "new");
    assert_eq!(h.content(&archive, "sub/keep.txt"), "keep");

    // "Paste into folder" adds into a folder of the archive.
    h.cursor(Side::Left, "local.txt");
    h.activate("clipboard-copy");
    h.cursor(Side::Right, "sub");
    h.activate("context-paste-folder");
    h.idle();
    assert_eq!(h.content(&archive, "sub/local.txt"), "local");

    let before = std::fs::read(&archive).unwrap();
    let refused = |reason: &str| {
        h.toast_with(reason);
        h.idle();
        assert_eq!(std::fs::read(&archive).unwrap(), before, "{reason}");
    };
    // Nothing is moved into the archive, by a drag or after a cut.
    std::fs::write(h.left.join("stays.txt"), "stays").unwrap();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("refresh");
    h.cursor(Side::Left, "stays.txt");
    h.drag(Side::Left, Side::Right, ModifierType::SHIFT_MASK);
    refused("Items cannot be moved into archives");
    h.cursor(Side::Left, "stays.txt");
    h.press(&["Control_L+x"]);
    h.paste_in(Side::Right);
    refused("Items cannot be moved into archives");
    assert!(h.left.join("stays.txt").exists());

    // A member of another archive.
    h.show(
        Side::Left,
        Harness::inside(&h.left.join("test.zip")),
        "guide.txt",
    );
    h.cursor(Side::Left, "guide.txt");
    h.activate("clipboard-copy");
    h.paste_in(Side::Right);
    refused("Items cannot be copied from one archive into another");
    h.drag(Side::Left, Side::Right, ModifierType::empty());
    refused("Items cannot be copied from one archive into another");

    // A file on a server.
    h.show(Side::Left, Harness::uri(&h.server), "remote.txt");
    h.cursor(Side::Left, "remote.txt");
    h.activate("clipboard-copy");
    h.paste_in(Side::Right);
    refused("Packing works only in local folders");
    h.drag(Side::Left, Side::Right, ModifierType::empty());
    refused("Packing works only in local folders");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn paste_and_drop_add_to_a_zip() {
    paste_and_drop_into("clipaddzip", "add.zip");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn paste_and_drop_add_to_a_tar() {
    paste_and_drop_into("clipaddtar", "add.tar");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_move_out_of_a_place_that_cannot_delete_is_refused_as_a_whole() {
    let h = Harness::new("clipmoveout");
    let guide = Harness::member(&h.left.join("test.zip"), "guide.txt");
    let remote = Location::Remote {
        uri: gio::File::for_path(h.server.join("remote.txt"))
            .uri()
            .to_string(),
    };
    // A cut of a server file together with a ZIP member: nothing moves.
    Interactions::test_set_internal_clipboard(vec![remote.clone(), guide], true);
    h.paste_in(Side::Right);
    h.toast_with("Items cannot be moved out of archives");
    h.idle();
    assert!(h.server.join("remote.txt").exists());
    assert!(!h.right.join("remote.txt").exists());
    assert!(!h.right.join("guide.txt").exists());

    // A member of a read-only disk image: its own file system decides.
    let card = h.right.join("card.img");
    let mut permissions = std::fs::metadata(&card).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&card, permissions).unwrap();
    let member = Harness::member(&card, "README.TXT");
    Interactions::test_set_internal_clipboard(vec![remote, member], true);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window
        .dispatch(Msg::Navigate(Location::local(h.server.join("sub"))));
    Harness::pump(Duration::from_millis(500));
    h.paste_in(Side::Right);
    h.toast_with("You do not have permission to change this folder");
    h.idle();
    assert!(h.server.join("remote.txt").exists());
    assert!(!h.server.join("sub/remote.txt").exists());
    assert!(!h.server.join("sub/README.TXT").exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_paste_of_several_items_counts_them() {
    let h = Harness::new("clipcount");
    h.cursor(Side::Left, "local.txt");
    h.activate("mark-all");
    h.activate("clipboard-copy");
    h.paste_in(Side::Right);
    h.toast_with("Copied items");
    assert!(
        h.toasts()
            .iter()
            .any(|toast| toast == "Copied items · 2 items"),
        "{:?}",
        h.toasts()
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn local_files_and_folders_pasted_into_their_folder_are_duplicated() {
    let h = Harness::new("clipinplace");
    std::fs::create_dir_all(h.left.join("dir.d/deep")).unwrap();
    std::fs::write(h.left.join("dir.d/deep/in.txt"), "in").unwrap();
    h.show(Side::Left, Location::local(&h.left), "local.txt");
    h.window.dispatch(Msg::Refresh);
    h.listed(Side::Left, "dir.d");

    h.cursor(Side::Left, "local.txt");
    h.press(&["Control_L+c"]);
    h.paste_in(Side::Left);
    h.wait("a copy", &|| h.left.join("local (1).txt").exists());
    h.idle();
    h.paste_in(Side::Left);
    h.wait("another copy", &|| h.left.join("local (2).txt").exists());
    h.idle();
    assert!(h.window.operations().test_question().is_none());

    h.cursor(Side::Left, "dir.d");
    h.press(&["Control_L+c"]);
    h.paste_in(Side::Left);
    h.wait("the folder", &|| {
        h.left.join("dir.d (1)/deep/in.txt").exists()
    });
    h.idle();

    // A drag with Ctrl into the own folder copies too; without it, nothing.
    h.cursor(Side::Left, "local.txt");
    h.drag(Side::Left, Side::Left, ModifierType::CONTROL_MASK);
    h.wait("a dragged copy", &|| h.left.join("local (3).txt").exists());
    h.idle();
    h.drag(Side::Left, Side::Left, ModifierType::empty());
    assert!(h.window.operations().test_question().is_none());

    h.cursor(Side::Left, "local.txt");
    h.press(&["Control_L+x"]);
    h.paste_in(Side::Left);
    h.toast_with("1 item is already in this folder");
    h.idle();
    assert!(h.window.operations().test_question().is_none());
    assert_eq!(
        read(&h.left.join("local.txt")),
        read(&h.left.join("local (1).txt"))
    );
    assert!(!h.left.join("local (4).txt").exists());
}

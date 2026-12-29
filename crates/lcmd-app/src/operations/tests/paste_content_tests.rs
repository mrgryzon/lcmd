//! GUI tests of pasting clipboard text and images as a new file: the name
//! dialog, validation, the written content, the cursor, the policy and the
//! file paste that must stay unchanged.
//! Ignored: each must run in its own process on an isolated X11 display.

#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right] {
            std::fs::create_dir_all(dir.join("aaa")).unwrap();
        }
        for name in ["bbb.txt", "ccc.txt", "zzz.txt"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        std::fs::write(right.join("ddd.txt"), "ddd").unwrap();
        crate::tests::test_input::write_zip(&left.join("test.zip"), &[("guide.txt", "hello")]);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config").join("lcmd.toml"),
            std::env::var("LCMD_TEST_CONFIG").unwrap_or_default(),
        )
        .unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
        let window = LcmdWindow::new(
            &app,
            state,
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
            left,
            right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings and infos", &|| {
            [Side::Left, Side::Right].iter().all(|side| {
                harness.window.panel(*side).entries().len() >= 2
                    && harness.window.panel_fs_info(*side).is_some()
            })
        });
        harness.window.panel(Side::Left).focus_list();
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
        let deadline = Instant::now() + PATIENCE;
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

    fn clipboard() -> gtk::gdk::Clipboard {
        gtk::gdk::Display::default().unwrap().clipboard()
    }

    fn paste_key(&self) {
        self.window.panel(Side::Left).focus_list();
        self.press(&["Control_L+v"]);
    }

    fn dialog(&self) -> crate::dialogs::question_dialog::QuestionDialog {
        self.wait("paste dialog", &|| self.try_dialog().is_some());
        let dialog = self.try_dialog().unwrap();
        // Before that a key goes to the panel, or finds the button off.
        let entry = Self::entry_of(&dialog);
        self.wait("name entry focused", &|| {
            gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|focus| focus.is_ancestor(&entry))
                && dialog.is_response_enabled("create")
        });
        dialog
    }

    fn try_dialog(&self) -> Option<crate::dialogs::question_dialog::QuestionDialog> {
        self.window.visible_dialog().and_then(|dialog| {
            dialog
                .downcast::<crate::dialogs::question_dialog::QuestionDialog>()
                .ok()
        })
    }

    fn entry_of(dialog: &crate::dialogs::question_dialog::QuestionDialog) -> gtk::Entry {
        fn find(widget: &gtk::Widget) -> Option<gtk::Entry> {
            if let Some(entry) = widget.downcast_ref::<gtk::Entry>() {
                return Some(entry.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find(&current) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        find(dialog.extra_child().unwrap().upcast_ref()).expect("name entry")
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

    fn cursor(&self, side: Side) -> Option<String> {
        self.window
            .panel(side)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn pasted_text_becomes_a_named_file_with_the_cursor_on_it() {
    let h = Harness::new("pastetext");
    Harness::clipboard().set_text("hello\nworld é");
    Harness::pump(Duration::from_millis(300));
    h.paste_key();
    let dialog = h.dialog();
    let entry = Harness::entry_of(&dialog);
    assert_eq!(entry.text(), "Pasted text.txt");
    h.press(&["Return"]);
    let file = h.left.join("Pasted text.txt");
    h.wait("file created", &|| file.exists());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\nworld é");
    h.wait("cursor on the new file", &|| {
        h.cursor(Side::Left).as_deref() == Some("Pasted text.txt")
    });
    assert!(h.try_dialog().is_none());
    let leftovers = std::fs::read_dir(&h.left)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".lcmd-")
        })
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_existing_name_is_never_suggested_or_accepted() {
    let h = Harness::new("pasteexisting");
    std::fs::write(h.left.join("Pasted text.txt"), "old").unwrap();
    Harness::clipboard().set_text("new");
    Harness::pump(Duration::from_millis(300));
    h.paste_key();
    let dialog = h.dialog();
    let entry = Harness::entry_of(&dialog);
    assert_eq!(entry.text(), "Pasted text (2).txt");
    assert!(dialog.is_response_enabled("create"));
    entry.set_text("Pasted text.txt");
    assert!(!dialog.is_response_enabled("create"), "existing name");
    assert!(entry.has_css_class("error"));
    entry.set_text("");
    assert!(!dialog.is_response_enabled("create"), "empty name");
    entry.set_text("a/b.txt");
    assert!(!dialog.is_response_enabled("create"), "invalid character");
    entry.set_text("Pasted text (2).txt");
    assert!(dialog.is_response_enabled("create"));
    h.press(&["Return"]);
    h.wait("file created", &|| {
        h.left.join("Pasted text (2).txt").exists()
    });
    assert_eq!(
        std::fs::read_to_string(h.left.join("Pasted text.txt")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(h.left.join("Pasted text (2).txt")).unwrap(),
        "new"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn escape_cancels_without_creating_anything() {
    let h = Harness::new("pasteescape");
    Harness::clipboard().set_text("never written");
    Harness::pump(Duration::from_millis(300));
    let before = std::fs::read_dir(&h.left).unwrap().count();
    h.paste_key();
    let _ = h.dialog();
    h.press(&["Escape"]);
    h.wait("dialog closed", &|| h.try_dialog().is_none());
    Harness::pump(Duration::from_millis(500));
    assert_eq!(std::fs::read_dir(&h.left).unwrap().count(), before);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_pasted_image_is_saved_as_a_png_of_the_same_size() {
    let h = Harness::new("pasteimage");
    let pixels = vec![200_u8; 5 * 3 * 4];
    let texture = gtk::gdk::MemoryTexture::new(
        5,
        3,
        gtk::gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(pixels),
        5 * 4,
    );
    Harness::clipboard().set_texture(&texture);
    Harness::pump(Duration::from_millis(300));
    h.paste_key();
    let dialog = h.dialog();
    assert_eq!(Harness::entry_of(&dialog).text(), "Pasted image.png");
    h.press(&["Return"]);
    let file = h.left.join("Pasted image.png");
    h.wait("image created", &|| file.exists());
    let data = std::fs::read(&file).unwrap();
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n");
    let width = u32::from_be_bytes(data[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(data[20..24].try_into().unwrap());
    assert_eq!((width, height), (5, 3));
}

/// The clipboard of another program: a second connection to the display, which
/// GDK on Windows does not give.
#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_image_that_another_program_offers_as_tiff_is_decoded_by_its_content() {
    let h = Harness::new("pasteforeign");
    let name = gtk::gdk::Display::default().unwrap().name();
    let other = gtk::gdk::Display::open(Some(name.as_str())).expect("second connection");
    let offer = |bytes: &'static [u8]| {
        let content =
            gtk::gdk::ContentProvider::for_bytes("image/tiff", &glib::Bytes::from_static(bytes));
        other.clipboard().set_content(Some(&content)).unwrap();
        h.wait("offered", &|| {
            let clipboard = Harness::clipboard();
            !clipboard.is_local() && clipboard.formats().contain_mime_type("image/tiff")
        });
    };
    // An ICNS file around a PNG: nothing opens it.
    offer(b"icns\0\0\0\x18ic08\0\0\0\x10\x89PNG\r\n\x1a\n");
    h.paste_key();
    Harness::pump(Duration::from_millis(500));
    assert!(h.try_dialog().is_none());

    let turned = crate::tests::turned::fixtures();
    let (_, tiff) = turned
        .iter()
        .find(|(name, _)| *name == "turned-6.tif")
        .unwrap();
    offer(tiff);
    h.paste_key();
    let dialog = h.dialog();
    assert_eq!(Harness::entry_of(&dialog).text(), "Pasted image.png");
    h.press(&["Return"]);
    let file = h.left.join("Pasted image.png");
    h.wait("image created", &|| file.exists());
    let data = std::fs::read(&file).unwrap();
    let side = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
    assert_eq!((side(16), side(20)), (48, 32));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn files_on_the_clipboard_still_paste_as_files() {
    let h = Harness::new("pastefiles");
    h.window
        .panel(Side::Left)
        .select_location(&Location::local(h.left.join("bbb.txt")));
    h.window.interactions().activate("clipboard-copy");
    Harness::pump(Duration::from_millis(300));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.panel(Side::Right).focus_list();
    h.press(&["Control_L+v"]);
    h.wait("file pasted", &|| h.right.join("bbb.txt").exists());
    assert!(h.try_dialog().is_none());
    assert!(!h.right.join("Pasted text.txt").exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn pasting_content_into_a_zip_is_refused_with_a_reason() {
    let h = Harness::new("pastezip");
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(h.left.join("test.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    h.wait("archive listing and info", &|| {
        h.window.panel_fs_info(Side::Left).is_some()
            && h.window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|e| e.name == "guide.txt")
    });
    Harness::clipboard().set_text("text");
    Harness::pump(Duration::from_millis(300));
    h.paste_key();
    h.wait("denied toast", &|| {
        h.toasts()
            .iter()
            .any(|t| t == "Files cannot be created inside archives")
    });
    assert!(h.try_dialog().is_none());
}

/// Writes `LCMD_PASTE_SHOT` (a PNG path) with the window showing the name
/// dialog for an image; a manual check of the look, not an assertion.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn screenshot_of_the_name_dialog() {
    let Ok(path) = std::env::var("LCMD_PASTE_SHOT") else {
        return;
    };
    let h = Harness::new("pasteshot");
    let pixels: Vec<u8> = (0..160 * 100)
        .flat_map(|i| {
            [
                (i % 160 * 255 / 160) as u8,
                (i / 160 * 255 / 100) as u8,
                150,
                255,
            ]
        })
        .collect();
    let texture = gtk::gdk::MemoryTexture::new(
        160,
        100,
        gtk::gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(pixels),
        160 * 4,
    );
    Harness::clipboard().set_texture(&texture);
    Harness::pump(Duration::from_millis(300));
    h.paste_key();
    let dialog = h.dialog();
    Harness::entry_of(&dialog).set_text("Pasted image.png");
    Harness::pump(Duration::from_millis(800));
    let paintable = gtk::WidgetPaintable::new(Some(&h.window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(
        &snapshot,
        f64::from(h.window.width()),
        f64::from(h.window.height()),
    );
    let node = snapshot.to_node().expect("render node");
    let renderer = h.window.native().unwrap().renderer().unwrap();
    let image = renderer.render_texture(&node, None);
    assert!(image.save_to_png(&path).is_ok());
}

/// The folder is looked at off the main thread, for the name proposed and for
/// the one typed.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_slow_folder_is_waited_for_before_the_name_is_asked() {
    use std::sync::atomic::Ordering;

    use crate::operations::destination::HOLD;

    let h = Harness::new("pasteslow");
    Harness::clipboard().set_text("hello");
    Harness::pump(Duration::from_millis(300));
    HOLD.store(true, Ordering::Relaxed);
    h.paste_key();
    h.paste_key();
    let asked_early = h.try_dialog().is_some();
    let toasts = h.toasts();
    HOLD.store(false, Ordering::Relaxed);
    assert!(!asked_early);
    assert!(toasts.iter().any(|text| text == "Pasting…"), "{toasts:?}");
    let dialog = h.dialog();
    let entry = Harness::entry_of(&dialog);
    assert_eq!(entry.text(), "Pasted text.txt");

    HOLD.store(true, Ordering::Relaxed);
    entry.set_text("bbb.txt");
    Harness::pump(Duration::from_millis(600));
    let unknown = dialog.is_response_enabled("create");
    HOLD.store(false, Ordering::Relaxed);
    assert!(unknown, "nothing is claimed before the folder answers");
    h.wait("the name known to be taken", &|| {
        !dialog.is_response_enabled("create")
    });
}

//! GUI tests of "Encode file…" and "Decode file…": the encode dialog writes
//! Base64 parts into the other panel's folder, decoding the marked parts there
//! gives the original back, and a MIME message gives its attachments (one with
//! an RFC 2231 name). Ignored: each must run in its own process on an
//! isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::coding::{Format, SplitUnit};
use lcmd_core::{AppState, ConfigStore, Location, Mask, Msg, Side};

use crate::{
    places::gui_tests::places_tests::screenshot,
    window::{LcmdWindow, WindowOptions},
};

const SIZE: usize = 5000;

fn content() -> Vec<u8> {
    (0..SIZE)
        .map(|index| u8::try_from((index * 31 + index / 977) % 256).unwrap())
        .collect()
}

/// A message with a text body and two attachments: one plain name, one an
/// RFC 2231 name with a charset and continuations.
const MESSAGE: &str = "From: Sender <sender@example.com>\r
To: someone@example.com\r
Subject: Two files\r
MIME-Version: 1.0\r
Content-Type: multipart/mixed; boundary=\"b1\"\r
\r
--b1\r
Content-Type: text/plain; charset=utf-8\r
\r
See the files.\r
--b1\r
Content-Type: text/plain; name=\"notes.txt\"\r
Content-Disposition: attachment; filename=\"notes.txt\"\r
Content-Transfer-Encoding: quoted-printable\r
\r
first line=\r
 continued\r
--b1\r
Content-Type: application/octet-stream\r
Content-Disposition: attachment;\r
 filename*0*=UTF-8''%C5%BC%C3%B3%C5%82w;\r
 filename*1*=%20report.bin\r
Content-Transfer-Encoding: base64\r
\r
AAECAwQF\r
--b1--\r
";

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
    directory: std::path::PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let work = directory.join("work");
        std::fs::create_dir_all(work.join("data")).unwrap();
        std::fs::create_dir_all(work.join("out")).unwrap();
        std::fs::write(work.join("data/photo.bin"), content()).unwrap();
        std::fs::write(work.join("out/message.eml"), MESSAGE).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(
                Location::local(work.join("data")),
                Location::local(work.join("out")),
            ),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            _app: app,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| harness.contains(Side::Left, "photo.bin"));
        harness.wait("other listing", &|| {
            harness.contains(Side::Right, "message.eml")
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
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn data(&self) -> std::path::PathBuf {
        self.directory.join("work").join("data")
    }

    fn out(&self) -> std::path::PathBuf {
        self.directory.join("work").join("out")
    }

    fn contains(&self, side: Side, name: &str) -> bool {
        self.window
            .panel(side)
            .entries()
            .iter()
            .any(|entry| entry.name.to_string_lossy() == name)
    }

    /// Puts the cursor of the left panel on the file `name` and makes the
    /// left panel active.
    fn select(&self, name: &str) {
        self.wait(name, &|| self.contains(Side::Left, name));
        let selection = self.window.panel(Side::Left).selection();
        let position = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name.to_string_lossy() == name)
            })
            .unwrap_or_else(|| panic!("{name} not listed"));
        selection.set_selected(position);
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        Self::pump(Duration::from_millis(100));
    }

    /// Marks the files of the right panel that match `mask` and makes the
    /// right panel active.
    fn mark_right(&self, mask: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Right));
        self.window.dispatch(Msg::MarkMask {
            mask: Mask::parse(mask).unwrap(),
            marked: true,
        });
        Self::pump(Duration::from_millis(200));
    }

    fn find(&self, name: &str) -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = walk(&current, name) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        walk(self.window.upcast_ref(), name)
    }

    fn get<T: IsA<gtk::Widget>>(&self, name: &str) -> T {
        self.find(name)
            .unwrap_or_else(|| panic!("missing widget {name}"))
            .downcast::<T>()
            .unwrap_or_else(|_| panic!("widget {name} has another type"))
    }

    fn names(&self, folder: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn index_of<T: PartialEq>(all: &[T], wanted: &T) -> u32 {
    u32::try_from(all.iter().position(|item| item == wanted).unwrap()).unwrap()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn encode_as_base64_in_three_parts_and_decode_them_in_the_other_panel() {
    let h = Harness::new("encodedecode");
    h.select("photo.bin");
    h.window.operations().encode_files();
    h.wait("encode dialog", &|| h.find("encode-dialog").is_some());
    Harness::pump(Duration::from_millis(300));
    // The other panel's folder is the default.
    assert_eq!(
        h.get::<gtk::Entry>("encode-folder").text(),
        h.out().display().to_string()
    );
    h.get::<gtk::DropDown>("encode-format")
        .set_selected(index_of(&Format::ALL, &Format::Base64));
    h.get::<gtk::CheckButton>("encode-wrap").set_active(true);
    h.get::<gtk::SpinButton>("encode-line-length")
        .set_value(76.0);
    h.get::<gtk::CheckButton>("encode-split").set_active(true);
    // 5000 bytes are 88 lines of Base64: 30 lines a part make three parts.
    h.get::<gtk::DropDown>("encode-split-unit")
        .set_selected(index_of(&SplitUnit::ALL, &SplitUnit::Lines));
    h.get::<gtk::SpinButton>("encode-split-amount")
        .set_value(30.0);
    Harness::pump(Duration::from_millis(100));
    assert!(
        h.get::<gtk::Label>("encode-note")
            .label()
            .contains("photo.bin.b64.001")
    );
    screenshot("encode-dialog");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("encode-dialog-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    h.get::<gtk::Button>("encode-submit").emit_clicked();
    let parts = [
        "photo.bin.b64.001",
        "photo.bin.b64.002",
        "photo.bin.b64.003",
    ];
    let out = h.out();
    h.wait("parts written", &|| {
        parts.iter().all(|part| out.join(part).is_file())
    });
    h.wait("dialog closed", &|| h.find("encode-dialog").is_none());
    h.wait("job done", &|| h.window.operations().test_jobs_idle());
    assert!(!out.join("photo.bin.b64.004").exists());
    // The choices are remembered.
    let remembered = h.window.config_snapshot().encode;
    assert!(remembered.split);
    assert_eq!(remembered.split_unit, SplitUnit::Lines);
    assert_eq!(remembered.split_amount, 30);

    // The original goes, so decoding back into its folder writes it anew.
    let original = std::fs::read(h.data().join("photo.bin")).unwrap();
    std::fs::remove_file(h.data().join("photo.bin")).unwrap();
    h.window.dispatch(Msg::Refresh);
    h.wait("parts listed", &|| {
        parts.iter().all(|part| h.contains(Side::Right, part))
    });
    h.mark_right("*.b64.*");
    h.window.operations().decode_files();
    h.get::<gtk::Button>("decode-submit").emit_clicked();
    let decoded = h.data().join("photo.bin");
    h.wait("decoded", &|| {
        decoded.is_file() && h.window.operations().test_jobs_idle()
    });
    assert_eq!(std::fs::read(&decoded).unwrap(), original);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn decoding_a_message_writes_its_attachments() {
    let h = Harness::new("decodemessage");
    h.wait("message listed", &|| h.contains(Side::Right, "message.eml"));
    h.mark_right("*.eml");
    h.window.operations().decode_files();
    h.wait("decode dialog", &|| h.find("decode-dialog").is_some());
    Harness::pump(Duration::from_millis(300));
    screenshot("decode-dialog");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("decode-dialog-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    h.get::<gtk::Button>("decode-submit").emit_clicked();
    let data = h.data();
    let special = "żółw report.bin";
    h.wait("attachments written", &|| {
        data.join("notes.txt").is_file()
            && data.join(special).is_file()
            && h.window.operations().test_jobs_idle()
    });
    assert_eq!(
        std::fs::read(data.join("notes.txt")).unwrap(),
        b"first line continued"
    );
    assert_eq!(
        std::fs::read(data.join(special)).unwrap(),
        [0, 1, 2, 3, 4, 5]
    );
    // Only the two attachments, not the text body.
    assert_eq!(h.names(&data), ["notes.txt", "photo.bin", special]);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn encode_and_decode_need_files() {
    let h = Harness::new("encodenofiles");
    std::fs::create_dir(h.data().join("folder")).unwrap();
    h.window.dispatch(Msg::Refresh);
    h.select("folder");
    h.window.operations().encode_files();
    Harness::pump(Duration::from_millis(200));
    assert!(h.find("encode-dialog").is_none());
    h.window.operations().decode_files();
    Harness::pump(Duration::from_millis(300));
    assert!(h.window.operations().test_jobs_idle());
    assert_eq!(h.names(&h.out()), ["message.eml"]);
}

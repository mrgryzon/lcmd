//! GUI tests of the folder field of the split, combine, encode and decode
//! dialogs: a typed relative folder, a folder that does not exist yet, an
//! entry of the history and a path that cannot be a folder. Ignored: each must
//! run in its own process on an isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::tests::patience::PATIENCE;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
    directory: PathBuf,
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
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let data = directory.join("work/data");
        std::fs::create_dir_all(data.join("sub")).unwrap();
        std::fs::create_dir_all(directory.join("work/out")).unwrap();
        std::fs::write(data.join("a.txt"), "abc").unwrap();
        std::fs::write(data.join("join.001"), "one ").unwrap();
        std::fs::write(data.join("join.002"), "two").unwrap();
        std::fs::write(
            data.join("hello.b64"),
            "begin-base64 644 hello\naGVsbG8=\n====\n",
        )
        .unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(
                Location::local(&data),
                Location::local(directory.join("work/out")),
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
        harness.wait("listing", &|| {
            harness.window.panel(Side::Left).entries().len() == 5
        });
        harness
    }

    fn data(&self) -> PathBuf {
        self.directory.join("work/data")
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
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
            .and_then(|widget| widget.downcast::<T>().ok())
            .unwrap_or_else(|| panic!("missing widget {name}"))
    }

    /// Opens the dialog `kind` with the cursor on the file `file`.
    fn open(&self, kind: &str, file: &str) {
        let selection = self.window.panel(Side::Left).selection();
        let position = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name.to_string_lossy() == file)
            })
            .unwrap_or_else(|| panic!("{file} not listed"));
        selection.set_selected(position);
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(100));
        let operations = self.window.operations();
        match kind {
            "split" => operations.split_file(),
            "combine" => operations.combine_files(),
            "encode" => operations.encode_files(),
            _ => operations.decode_files(),
        }
        self.wait("dialog", &|| self.find(&format!("{kind}-folder")).is_some());
        Self::pump(Duration::from_millis(300));
    }

    fn submit(&self, kind: &str, folder: &str) {
        self.get::<gtk::Entry>(&format!("{kind}-folder"))
            .set_text(folder);
        self.get::<gtk::Button>(&format!("{kind}-submit"))
            .emit_clicked();
    }

    fn finished(&self, kind: &str, written: &Path) {
        self.wait(&format!("{written:?}"), &|| {
            written.is_file() && self.window.operations().test_jobs_idle()
        });
        self.wait("dialog closed", &|| {
            self.find(&format!("{kind}-folder")).is_none()
        });
    }

    fn close(&self, kind: &str) {
        self.press(&["Escape"]);
        self.wait("dialog closed", &|| {
            self.find(&format!("{kind}-folder")).is_none()
        });
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// The whole of what the four dialogs share: `output` is the file the job of
/// the dialog `kind`, opened on `file`, writes into the typed folder.
fn check_folder_field(kind: &str, file: &str, output: &str) {
    let h = Harness::new(&format!("targetfolder{kind}"));
    let data = h.data();
    let operations = h.window.operations().clone();
    // A name mask of Copy is no folder.
    operations.set_history(vec!["/tmp/*.bak".to_owned()]);

    h.open(kind, file);
    let folder = h.get::<gtk::Entry>(&format!("{kind}-folder"));
    assert_eq!(
        folder.text(),
        h.directory.join("work/out").display().to_string()
    );
    let arrow = folder.next_sibling().and_downcast::<gtk::Button>().unwrap();
    assert!(!arrow.is_sensitive(), "the mask is not listed");

    // A path below a file is refused in the dialog.
    h.submit(kind, "a.txt/below");
    let error = h.get::<gtk::Label>(&format!("{kind}-error"));
    assert!(error.is_visible());
    assert!(error.label().contains("a.txt"), "{}", error.label());
    assert!(operations.test_jobs_idle());
    folder.set_text("sub");
    assert!(!error.is_visible(), "typing hides the error");

    // A folder relative to the active panel.
    h.submit(kind, "sub");
    h.finished(kind, &data.join("sub").join(output));

    // A folder that does not exist yet, with its parents.
    h.open(kind, file);
    h.submit(kind, "new/deeper");
    let deeper = data.join("new/deeper");
    h.finished(kind, &deeper.join(output));

    // The history holds the whole path, and Alt+Down picks from it.
    assert_eq!(
        operations.history()[..2],
        [
            deeper.display().to_string(),
            data.join("sub").display().to_string()
        ]
    );
    std::fs::remove_dir_all(&deeper).unwrap();
    h.open(kind, file);
    let folder = h.get::<gtk::Entry>(&format!("{kind}-folder"));
    folder.grab_focus();
    Harness::pump(Duration::from_millis(300));
    h.press(&["Alt_L+Down", "Down", "Return"]);
    assert_eq!(folder.text(), deeper.display().to_string());
    assert!(
        h.find(&format!("{kind}-folder")).is_some(),
        "Enter in the list keeps the dialog"
    );
    h.press(&["Return"]);
    h.finished(kind, &deeper.join(output));

    // `~` is the home folder.
    let home = format!("lcmd-target-{kind}-{}", std::process::id());
    h.open(kind, file);
    h.submit(kind, &format!("~/{home}"));
    let home = glib::home_dir().join(home);
    h.finished(kind, &home.join(output));
    std::fs::remove_dir_all(home).unwrap();

    // An address that is no server's.
    h.open(kind, file);
    h.submit(kind, "sftp://");
    assert!(h.get::<gtk::Label>(&format!("{kind}-error")).is_visible());
    assert!(operations.test_jobs_idle());
    h.close(kind);

    h.open(kind, file);
    h.close(kind);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn split_takes_a_typed_new_remembered_or_bad_folder() {
    check_folder_field("split", "a.txt", "a.txt.001");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn combine_takes_a_typed_new_remembered_or_bad_folder() {
    check_folder_field("combine", "join.001", "join");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn encode_takes_a_typed_new_remembered_or_bad_folder() {
    check_folder_field("encode", "a.txt", "a.txt.b64");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn decode_takes_a_typed_new_remembered_or_bad_folder() {
    check_folder_field("decode", "hello.b64", "hello");
}

/// Decode asks only for the folder: Enter takes the suggested one at once.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn enter_decodes_into_the_other_panel_at_once() {
    let h = Harness::new("targetfolderenter");
    h.open("decode", "hello.b64");
    h.press(&["Return"]);
    h.finished("decode", &h.directory.join("work/out/hello"));
}

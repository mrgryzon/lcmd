//! GUI test of the Pack dialog. Ignored: it must run in its own process on an
//! isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, PackFormat, Side};

use crate::{
    places::gui_tests::places_tests::screenshot,
    window::{LcmdWindow, WindowOptions},
};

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
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::remove_dir_all(work.join("sub")).unwrap();
        let data = work.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("a.txt"), "plain text ".repeat(5000)).unwrap();
        std::fs::write(
            data.join("b.bin"),
            (0..=255u8).cycle().take(70_000).collect::<Vec<_>>(),
        )
        .unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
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
        harness.press(&[]);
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    /// A widget of the open dialog (or its popovers) by widget name.
    fn find(&self, name: &str) -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            if let Some(popover) = widget
                .downcast_ref::<gtk::MenuButton>()
                .and_then(gtk::MenuButton::popover)
                && let Some(found) = walk(popover.upcast_ref(), name)
            {
                return Some(found);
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

    fn label(&self, name: &str) -> gtk::Label {
        self.get(name)
    }

    fn work(&self) -> std::path::PathBuf {
        self.directory.join("work")
    }

    fn open_pack(&self) {
        self.window
            .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        self.window.panel(Side::Left).view().grab_focus();
        self.window.operations().pack();
        self.wait("pack dialog", &|| self.find("pack-dialog").is_some());
        Self::pump(Duration::from_millis(300));
    }

    fn closed(&self) -> bool {
        self.find("pack-dialog").is_none()
    }

    fn shown(&self, name: &str) -> bool {
        self.find(name).is_some_and(|widget| widget.is_visible())
    }

    fn select_format(&self, id: &str) {
        let formats = PackFormat::creatable(true);
        let index = formats.iter().position(|format| format.id() == id).unwrap();
        self.get::<gtk::DropDown>("pack-format")
            .set_selected(u32::try_from(index).unwrap());
        Self::pump(Duration::from_millis(200));
    }

    /// [`Self::wait`] for a file a pack job writes; a failure tells what is in
    /// the folder and what lcmd showed by then.
    fn wait_archive(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}\n{}",
                self.what_is_shown()
            );
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until the pack job is over and the panel lists the folder as it
    /// is then. Its file is there before that, and the panel may still list
    /// the temporary folder of 7z (where dot names are not hidden, as on
    /// Windows): the next dialog would take that as what to pack.
    fn wait_settled(&self) {
        self.wait("the panel after the job", &|| {
            let listed = self.window.panel(Side::Left).entries();
            self.window.operations().test_jobs_idle()
                && std::fs::read_dir(self.work()).is_ok_and(|files| {
                    let mut files: Vec<_> = files.flatten().map(|file| file.file_name()).collect();
                    let mut listed: Vec<_> =
                        listed.iter().map(|entry| entry.name.clone()).collect();
                    files.sort();
                    listed.sort();
                    files == listed
                })
        });
    }

    /// The files of the work folder, the state of the jobs and the texts of
    /// every window (dialogs, job progress, notices).
    fn what_is_shown(&self) -> String {
        use std::fmt::Write as _;

        fn texts(widget: &gtk::Widget, found: &mut Vec<String>) {
            if let Some(label) = widget.downcast_ref::<gtk::Label>()
                && widget.is_mapped()
                && !label.text().is_empty()
            {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                texts(&current, found);
                child = current.next_sibling();
            }
        }
        let files: Vec<_> = std::fs::read_dir(self.work())
            .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
            .unwrap_or_default();
        let mut shown = format!(
            "work folder: {files:?}\njobs idle: {}\ncursor: {:?}",
            self.window.operations().test_jobs_idle(),
            self.window
                .panel(Side::Left)
                .selected_entry()
                .map(|entry| entry.name.clone()),
        );
        for window in gtk::Window::list_toplevels() {
            let Ok(window) = window.downcast::<gtk::Widget>() else {
                continue;
            };
            let mut found = Vec::new();
            texts(&window, &mut found);
            if !found.is_empty() {
                let _ = write!(shown, "\nwindow {}: {found:?}", window.type_());
            }
        }
        shown
    }

    /// `7z t` with the password on standard input.
    fn seven_zip_ok(archive: &std::path::Path, password: Option<&str>) -> bool {
        use std::io::Write;
        let mut child = std::process::Command::new("7z")
            .arg("t")
            .arg(archive)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if let Some(password) = password {
            let _ = writeln!(stdin, "{password}");
        }
        drop(stdin);
        child.wait().unwrap().success()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn pack_dialog_options_follow_the_format_and_pack_an_encrypted_zip() {
    let h = Harness::new("packdialog");
    h.open_pack();

    // Defaults: zip with levels and (7z present) encryption, nothing 7z-only.
    assert!(h.shown("pack-row-level") && h.shown("pack-row-encryption"));
    assert!(!h.shown("pack-row-password") && !h.shown("pack-row-solid"));
    assert!(!h.shown("pack-row-volumes") && !h.shown("pack-row-names"));
    assert_eq!(
        h.get::<gtk::Entry>("pack-path").text(),
        h.work().join("data.zip").to_str().unwrap()
    );
    let level = h.get::<gtk::SpinButton>("pack-level");
    assert_eq!((level.value_as_int(), level.range()), (6, (0.0, 9.0)));
    let preset = h.get::<gtk::DropDown>("pack-level-preset");
    assert_eq!(preset.selected(), 2, "Normal preset");
    level.set_value(9.0);
    assert_eq!(preset.selected(), 3, "Maximum preset follows the number");
    level.set_value(4.0);
    assert_eq!(preset.selected(), 4, "Custom");
    screenshot("pack-zip");
    level.set_value(6.0);

    let mut seen = Vec::new();
    for format in PackFormat::creatable(true) {
        h.select_format(format.id());
        let caps = format.caps(true);
        assert_eq!(
            h.shown("pack-row-level"),
            caps.level.is_some(),
            "{format:?}"
        );
        assert_eq!(h.shown("pack-row-extreme"), caps.extreme, "{format:?}");
        assert_eq!(
            h.shown("pack-row-encryption"),
            caps.encryption.len() > 1,
            "{format:?}"
        );
        assert_eq!(h.shown("pack-row-solid"), caps.solid, "{format:?}");
        assert_eq!(h.shown("pack-row-threads"), caps.multithread, "{format:?}");
        assert_eq!(h.shown("pack-row-volumes"), caps.volumes, "{format:?}");
        assert!(
            !h.shown("pack-row-password"),
            "no password without encryption"
        );
        let path = h.get::<gtk::Entry>("pack-path").text();
        assert!(path.ends_with(format.suffix()), "{path} {format:?}");
        if let Some(spec) = caps.level {
            let level = h.get::<gtk::SpinButton>("pack-level");
            assert_eq!(level.range(), (f64::from(spec.min), f64::from(spec.max)));
            assert_eq!(level.value_as_int().cast_unsigned(), spec.default);
        }
        screenshot(&format!("pack-{}", format.id().replace('.', "-")));
        if caps.encryption.len() > 1 {
            let encryption = h.get::<gtk::DropDown>("pack-encryption");
            encryption.set_selected(u32::try_from(caps.encryption.len() - 1).unwrap());
            Harness::pump(Duration::from_millis(200));
            assert!(h.shown("pack-row-password") && h.shown("pack-row-confirm"));
            assert_eq!(h.shown("pack-row-names"), caps.encrypt_names, "{format:?}");
            assert!(!h.shown("pack-zipcrypto-warning"));
            screenshot(&format!("pack-{}-encrypted", format.id()));
            if format == PackFormat::Zip {
                encryption.set_selected(1);
                assert!(h.shown("pack-zipcrypto-warning"));
                screenshot("pack-zip-zipcrypto");
            }
            encryption.set_selected(0);
            Harness::pump(Duration::from_millis(100));
            assert!(!h.shown("pack-row-password"));
        }
        seen.push(format.id());
    }
    assert_eq!(
        seen,
        ["zip", "7z", "tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar"]
    );

    // An encrypted zip: validation first, then Enter packs.
    h.select_format("zip");
    h.get::<gtk::DropDown>("pack-encryption").set_selected(2);
    Harness::pump(Duration::from_millis(100));
    let password = h.get::<gtk::PasswordEntry>("pack-password");
    let confirm = h.get::<gtk::PasswordEntry>("pack-confirm");
    let submit = h.get::<gtk::Button>("pack-submit");
    submit.emit_clicked();
    assert!(h.label("pack-error").is_visible());
    assert!(h.label("pack-error").label().contains("Enter a password"));
    password.set_text("s3cret pass");
    confirm.set_text("s3cret pas");
    assert!(h.label("pack-error").label().contains("do not match"));
    submit.emit_clicked();
    assert!(!h.closed(), "mismatch blocks packing");
    screenshot("pack-zip-password-mismatch");
    confirm.set_text("s3cret pass");
    assert!(!h.label("pack-error").is_visible());
    assert!(!h.work().join("data.zip").exists());
    password.grab_focus();
    h.press(&["Return"]);
    h.wait("dialog closed", &|| h.closed());
    let archive = h.work().join("data.zip");
    h.wait("archive written", &|| {
        archive.exists() && Harness::seven_zip_ok(&archive, Some("s3cret pass"))
    });
    assert!(!Harness::seven_zip_ok(&archive, Some("wrong")));
    assert!(!Harness::seven_zip_ok(&archive, None));

    h.wait_settled();
    // The last format and options are remembered, the password is not.
    let pack = h.window.config_snapshot().pack;
    assert_eq!(pack.format, "zip");
    assert_eq!(
        pack.formats["zip"].encryption,
        lcmd_core::Encryption::Aes256
    );
    let config_text =
        std::fs::read_to_string(h.directory.join("config/config.toml")).unwrap_or_default();
    assert!(!config_text.contains("s3cret"), "{config_text}");
    h.open_pack();
    assert_eq!(h.get::<gtk::DropDown>("pack-encryption").selected(), 2);
    assert_eq!(h.get::<gtk::PasswordEntry>("pack-password").text(), "");
    let path = h.get::<gtk::Entry>("pack-path").text();
    // The new archive may already be the cursor row, whose name is then the stem.
    assert!(path.contains("data.zip"), "{path}");
    // Existing destination is refused (named explicitly: where the cursor
    // ends up after the first pack differs between platforms).
    h.get::<gtk::Entry>("pack-path")
        .set_text(&archive.to_string_lossy());
    password.set_text("x");
    h.get::<gtk::PasswordEntry>("pack-password").set_text("x");
    h.get::<gtk::PasswordEntry>("pack-confirm").set_text("x");
    h.get::<gtk::Button>("pack-submit").emit_clicked();
    assert!(h.label("pack-error").label().contains("already exists"));
    h.press(&["Escape"]);
    h.wait("escape closes", &|| h.closed());
}

/// The path field, with `name` typed in the folder of the harness.
fn type_name(h: &Harness, name: &str) {
    h.get::<gtk::Entry>("pack-path")
        .set_text(h.work().join(name).to_str().unwrap());
    Harness::pump(Duration::from_millis(200));
}

fn chosen(h: &Harness) -> &'static str {
    let index = h.get::<gtk::DropDown>("pack-format").selected() as usize;
    PackFormat::creatable(true)[index].id()
}

fn typed(h: &Harness) -> String {
    let path = h.get::<gtk::Entry>("pack-path").text();
    std::path::Path::new(path.as_str())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_typed_ending_and_the_format_never_disagree_unseen() {
    let h = Harness::new("packsuffix");
    h.open_pack();
    assert!(!h.shown("pack-row-name"));

    // A typed ending chooses the format.
    type_name(&h, "x.tar.gz");
    assert_eq!(chosen(&h), "tar.gz");
    assert!(!h.shown("pack-row-name"));
    type_name(&h, "x.TGZ");
    assert_eq!(chosen(&h), "tar.gz");
    assert!(!h.shown("pack-row-name"));
    // Another format changes the ending, of the short form too.
    h.select_format("zip");
    assert_eq!(typed(&h), "x.zip");
    type_name(&h, "x.7z");
    assert_eq!(chosen(&h), "7z");

    // An ending of no format: what the file will be called is shown.
    h.select_format("zip");
    type_name(&h, "backup.dat");
    assert_eq!(chosen(&h), "zip");
    assert!(h.shown("pack-row-name"));
    assert_eq!(
        h.label("pack-name-note").label(),
        "The archive will be created as \u{201c}backup.dat.zip\u{201d}"
    );
    screenshot("pack-name-note");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(500));
    screenshot("pack-name-note-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    h.get::<gtk::CheckButton>("pack-keep-name").set_active(true);
    assert_eq!(
        h.label("pack-name-note").label(),
        "The archive will be created as \u{201c}backup.dat\u{201d}"
    );
    // The format changes; the name the user keeps does not.
    h.select_format("7z");
    assert_eq!(typed(&h), "backup.dat");
    assert!(h.get::<gtk::CheckButton>("pack-keep-name").is_active());
    h.get::<gtk::Button>("pack-submit").emit_clicked();
    h.wait("dialog closed", &|| h.closed());
    let kept = h.work().join("backup.dat");
    h.wait_archive("kept name", &|| {
        kept.exists() && Harness::seven_zip_ok(&kept, None)
    });
    assert!(!h.work().join("backup.dat.7z").exists());

    h.wait_settled();
    // Without the choice the ending is added, as the line said.
    h.open_pack();
    h.select_format("zip");
    type_name(&h, "other.dat");
    h.get::<gtk::Button>("pack-submit").emit_clicked();
    h.wait("dialog closed", &|| h.closed());
    let added = h.work().join("other.dat.zip");
    h.wait_archive("added ending", &|| added.exists());
    assert!(!h.work().join("other.dat").exists());
}

/// The height of the dialog's content, once it has settled.
fn dialog_height(h: &Harness) -> i32 {
    Harness::pump(Duration::from_millis(700));
    h.get::<gtk::Box>("pack-dialog")
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_then(|scroller| scroller.parent())
        .unwrap()
        .height()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_dialog_is_as_high_as_the_fields_of_its_format() {
    let h = Harness::new("packheight");
    h.open_pack();
    h.select_format("tar.gz");
    let tar = dialog_height(&h);
    h.select_format("7z");
    let seven = dialog_height(&h);
    assert!(seven > tar, "{seven} {tar}");
    h.select_format("tar.gz");
    assert_eq!(dialog_height(&h), tar);
    screenshot("pack-tar-after-7z");
    // The password fields come and go.
    h.select_format("zip");
    let zip = dialog_height(&h);
    h.get::<gtk::DropDown>("pack-encryption").set_selected(2);
    assert!(dialog_height(&h) > zip);
    h.get::<gtk::DropDown>("pack-encryption").set_selected(0);
    assert_eq!(dialog_height(&h), zip);
}

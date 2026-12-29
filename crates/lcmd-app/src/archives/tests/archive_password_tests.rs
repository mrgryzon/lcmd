//! GUI tests of the archive password dialog: viewing encrypted ZIP members and
//! listing a 7z archive whose names are encrypted; the job dialog of an
//! encrypted folder of a disk image names a folder ("Skip this folder").
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, Location, Msg, ViewerOpenIn};
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

/// The password of `content.7z` and one that is wrong: long and unlike anything else
/// the app handles, so that finding it in a file or a command line means a leak.
const SEVEN_ZIP_PASSWORD: &str = "right-7z-probe-pw";
const SEVEN_ZIP_WRONG: &str = "wrong-7z-probe-pw";

struct Harness {
    window: LcmdWindow,
    work: PathBuf,
    _app: libadwaita::Application,
}

/// Runs the installed 7-Zip (the test container has it); `false` without one.
fn seven_zip(directory: &Path, arguments: &[&str]) -> bool {
    Command::new("7z")
        .current_dir(directory)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone()];
    let mut index = 0;
    while index < all.len() {
        let mut child = all[index].first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            all.push(current);
        }
        index += 1;
    }
    all
}

fn at(container: &Path, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(container)),
        inner: ArchivePath(inner.into()),
    }
}

impl Harness {
    fn new(id: &str) -> Option<Self> {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let work = directory.join("work");
        let source = directory.join("source");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("a.txt"), "alpha secret\n").unwrap();
        std::fs::write(source.join("b.txt"), "beta secret\n").unwrap();
        std::fs::write(source.join("c.json"), "{\n  \"key\": \"secret\"\n}\n").unwrap();
        let zip = work.join("secret.zip");
        let names = work.join("names.7z");
        let content = work.join("content.7z");
        if !seven_zip(
            &source,
            &[
                "a",
                "-t7z",
                "-mhe=off",
                &format!("-p{SEVEN_ZIP_PASSWORD}"),
                content.to_str()?,
                "a.txt",
                "b.txt",
            ],
        ) || !seven_zip(
            &source,
            &[
                "a",
                "-tzip",
                "-mem=AES256",
                "-pright",
                zip.to_str()?,
                "a.txt",
                "b.txt",
                "c.json",
            ],
        ) || !seven_zip(
            &source,
            &["a", "-t7z", "-mhe=on", "-pright", names.to_str()?, "a.txt"],
        ) {
            eprintln!("skipped: 7-Zip is not installed");
            return None;
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        store
            .set("viewer.open_in", ViewerOpenIn::WindowOverlay.as_str())
            .unwrap();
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
        window.set_default_size(1100, 760);
        window.present();
        let harness = Self {
            window,
            work,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        Self::pump(Duration::from_millis(600));
        Some(harness)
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

    fn names(&self) -> Vec<String> {
        self.window
            .panel(self.window.active())
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    /// Whether the panel of the active side shows its error page.
    fn error_page_shown(&self) -> bool {
        let panel = self.window.panel(self.window.active());
        descendants(panel.upcast_ref())
            .iter()
            .any(|widget| widget.is::<libadwaita::StatusPage>() && widget.is_mapped())
    }

    fn location(&self) -> Location {
        self.window.state_snapshot().active_tab().location.clone()
    }

    fn select(&self, name: &str) {
        let panel = self.window.panel(self.window.active());
        let selection = panel.selection();
        let index = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name == name)
            })
            .unwrap_or_else(|| panic!("missing {name}"));
        selection.set_selected(index);
        self.window.focus_active_panel();
        Self::pump(Duration::from_millis(300));
    }

    /// The open password dialog.
    fn dialog(&self) -> Option<libadwaita::Dialog> {
        self.window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == "archive-password-dialog")
    }

    fn wait_dialog(&self) -> libadwaita::Dialog {
        self.wait("password dialog", &|| self.dialog().is_some());
        self.dialog().unwrap()
    }

    fn part<T: IsA<gtk::Widget>>(&self, dialog: &libadwaita::Dialog, name: &str) -> T {
        descendants(dialog.upcast_ref())
            .into_iter()
            .find(|widget| widget.widget_name() == name)
            .and_then(|widget| widget.downcast::<T>().ok())
            .unwrap_or_else(|| panic!("no {name}"))
    }

    fn wrong_shown(&self, dialog: &libadwaita::Dialog) -> bool {
        self.part::<gtk::Label>(dialog, "archive-password-error")
            .is_visible()
    }

    /// Types `password` and unlocks with the button.
    fn unlock(&self, dialog: &libadwaita::Dialog, password: &str) {
        let entry = self.part::<gtk::PasswordEntry>(dialog, "archive-password-entry");
        entry.set_text(password);
        self.part::<gtk::Button>(dialog, "archive-password-unlock")
            .emit_clicked();
    }

    /// The text shown by the inline viewer (the rows of its list, or a text view).
    fn viewer_text(&self) -> String {
        if !crate::viewer::viewer_integration::inline_viewer_active(&self.window) {
            return String::new();
        }
        let widgets = descendants(self.window.upcast_ref());
        let rows = widgets
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::ListView>())
            .filter_map(gtk::ListView::model)
            .flat_map(|model| {
                (0..model.n_items())
                    .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
                    .map(|row| row.string().to_string())
                    .collect::<Vec<_>>()
            });
        let texts = widgets
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::TextView>())
            .map(|view| {
                let buffer = view.buffer();
                buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .to_string()
            });
        rows.chain(texts).collect()
    }

    /// Whether a row of the inline viewer is coloured (has a foreground
    /// colour attribute) and contains `text`.
    fn viewer_row_coloured(&self, text: &str) -> bool {
        descendants(self.window.upcast_ref())
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
            .any(|label| {
                label.text().contains(text)
                    && label.attributes().is_some_and(|list| {
                        list.attributes()
                            .iter()
                            .any(|a| a.type_() == gtk::pango::AttrType::Foreground)
                    })
            })
    }

    fn close_viewer(&self) {
        crate::viewer::viewer_integration::close_inline(&self.window);
        self.wait("viewer closed", &|| {
            !crate::viewer::viewer_integration::inline_viewer_active(&self.window)
        });
        Self::pump(Duration::from_millis(300));
    }
}

/// An encrypted JSON member is asked for its password, then shown in the full
/// viewer with its syntax colours and its own name.
#[test]
#[ignore = "GUI test: needs a display, run in its own process"]
fn encrypted_zip_member_shows_coloured_text_after_the_password() {
    let Some(h) = Harness::new("archivepasswordcolour") else {
        return;
    };
    h.window
        .dispatch(Msg::Navigate(at(&h.work.join("secret.zip"), "")));
    h.wait("archive listed", &|| {
        h.names().contains(&"c.json".to_owned())
    });
    h.select("c.json");
    h.press(&["F3"]);
    let dialog = h.wait_dialog();
    h.unlock(&dialog, "right");
    h.wait("dialog closed", &|| h.dialog().is_none());
    h.wait("coloured member", &|| h.viewer_row_coloured("key"));
    assert!(h.viewer_text().contains("\"secret\""));
    h.close_viewer();
    h.window.close();
}

#[test]
#[ignore = "GUI test: needs a display, run in its own process"]
fn encrypted_zip_member_asks_for_the_password_once_until_forgotten() {
    let Some(h) = Harness::new("archivepasswordview") else {
        return;
    };
    let zip = h.work.join("secret.zip");
    h.window.dispatch(Msg::Navigate(at(&zip, "")));
    h.wait("archive listed", &|| {
        h.names().contains(&"a.txt".to_owned())
    });

    // F3 on an encrypted member: the dialog names the archive.
    h.select("a.txt");
    h.press(&["F3"]);
    let dialog = h.wait_dialog();
    let body = h.part::<gtk::Label>(&dialog, "archive-password-body");
    assert!(body.label().contains("secret.zip"), "{}", body.label());
    assert!(!h.wrong_shown(&dialog));
    assert!(
        !h.part::<gtk::Button>(&dialog, "archive-password-unlock")
            .is_sensitive()
    );
    assert!(
        !crate::viewer::viewer_integration::inline_viewer_active(&h.window),
        "the viewer waits for the password"
    );

    // Wrong: the dialog stays and says so.
    h.unlock(&dialog, "wrong");
    h.wait("wrong password shown", &|| h.wrong_shown(&dialog));
    assert!(h.dialog().is_some(), "the dialog asks again");
    let entry = h.part::<gtk::PasswordEntry>(&dialog, "archive-password-entry");
    assert!(entry.text().is_empty(), "the refused password is cleared");
    assert!(entry.shows_peek_icon());

    // Right, with Enter: the viewer shows the member.
    h.wait("entry focused", &|| {
        gtk::prelude::GtkWindowExt::focus(&h.window)
            .is_some_and(|focus| focus.is_ancestor(&entry) || focus == entry)
    });
    entry.set_text("right");
    h.press(&["Return"]);
    h.wait("dialog closed", &|| h.dialog().is_none());
    h.wait("viewer shows the member", &|| {
        h.viewer_text().contains("alpha secret")
    });
    h.close_viewer();

    // The second member opens without asking.
    h.select("b.txt");
    h.press(&["F3"]);
    h.wait("viewer shows the second member", &|| {
        h.viewer_text().contains("beta secret")
    });
    assert!(h.dialog().is_none());
    h.close_viewer();

    // Forgotten: asked again; Cancel opens nothing.
    gio::prelude::ActionGroupExt::activate_action(&h.window, "forget-archive-passwords", None);
    Harness::pump(Duration::from_millis(300));
    h.select("a.txt");
    h.press(&["F3"]);
    let dialog = h.wait_dialog();
    assert!(!h.wrong_shown(&dialog));
    h.part::<gtk::Button>(&dialog, "archive-password-cancel")
        .emit_clicked();
    h.wait("dialog cancelled", &|| h.dialog().is_none());
    Harness::pump(Duration::from_millis(500));
    assert!(!crate::viewer::viewer_integration::inline_viewer_active(
        &h.window
    ));
    assert_eq!(h.location(), at(&zip, ""), "the panel stays in the archive");
}

#[test]
#[ignore = "GUI test: needs a display, run in its own process"]
fn archive_with_encrypted_names_asks_before_listing_and_cancel_goes_back() {
    let Some(h) = Harness::new("archivepasswordlist") else {
        return;
    };
    let names = h.work.join("names.7z");
    let start = h.location();
    h.window.dispatch(Msg::Navigate(at(&names, "")));
    let dialog = h.wait_dialog();
    assert!(
        h.part::<gtk::Label>(&dialog, "archive-password-body")
            .label()
            .contains("names.7z")
    );
    // While the prompt is open the panel keeps its folder: same location, same
    // entries, no error page, no history entry for the archive.
    let before = h.names();
    assert!(before.contains(&"names.7z".to_owned()));
    let history = format!("{:?}", h.window.state_snapshot().active_tab().history);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(h.location(), start);
    assert_eq!(h.names(), before);
    assert!(!h.error_page_shown(), "error page behind the prompt");
    // Cancel: nothing changed.
    h.part::<gtk::Button>(&dialog, "archive-password-cancel")
        .emit_clicked();
    h.wait("dialog closed", &|| h.dialog().is_none());
    Harness::pump(Duration::from_millis(500));
    assert_eq!(h.location(), start);
    h.wait("listing", &|| h.names() == before);
    assert!(!h.error_page_shown());
    assert_eq!(
        format!("{:?}", h.window.state_snapshot().active_tab().history),
        history
    );

    // Wrong, then right: the archive is listed.
    h.window.dispatch(Msg::Navigate(at(&names, "")));
    let dialog = h.wait_dialog();
    h.unlock(&dialog, "wrong");
    h.wait("wrong password shown", &|| h.wrong_shown(&dialog));
    // 7-Zip cannot tell a wrong password from a damaged archive here.
    assert_eq!(
        h.part::<gtk::Label>(&dialog, "archive-password-error")
            .label(),
        "Wrong password, or the archive is damaged"
    );
    if let Some(shots) = std::env::var_os("LCMD_SHOT_DIR") {
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        for (scheme_name, scheme) in [
            ("light", libadwaita::ColorScheme::ForceLight),
            ("dark", libadwaita::ColorScheme::ForceDark),
        ] {
            libadwaita::StyleManager::default().set_color_scheme(scheme);
            Harness::pump(Duration::from_millis(900));
            crate::devtools::window_texture(&h.window)
                .expect("window texture")
                .save_to_png(
                    std::path::Path::new(&shots).join(format!("password-{scheme_name}.png")),
                )
                .unwrap();
        }
    }
    assert_eq!(h.location(), start);
    assert!(!h.error_page_shown());
    h.unlock(&dialog, "right");
    h.wait("dialog closed", &|| h.dialog().is_none());
    h.wait("archive listed", &|| h.names() == ["a.txt"]);
    assert_eq!(h.location(), at(&names, ""));
}

/// The 7z archive with encrypted data but plain names: it lists without a question,
/// and viewing, copying, unpacking and testing ask for the password (a wrong one is
/// refused, Cancel leaves the panel usable). The password reaches no file.
#[test]
#[ignore = "GUI test: needs a display, run in its own process"]
fn encrypted_7z_content_asks_for_view_copy_unpack_and_test() {
    let Some(h) = Harness::new("sevenzippassword") else {
        return;
    };
    let archive = h.work.join("content.7z");
    h.window.dispatch(Msg::Navigate(at(&archive, "")));
    h.wait("archive listed", &|| {
        h.names().contains(&"a.txt".to_owned())
    });
    assert!(h.dialog().is_none(), "plain names list without a password");

    // F3: wrong, Cancel (nothing opens, the panel stays), then right.
    h.select("a.txt");
    h.press(&["F3"]);
    let dialog = h.wait_dialog();
    h.unlock(&dialog, SEVEN_ZIP_WRONG);
    h.wait("wrong password shown", &|| h.wrong_shown(&dialog));
    h.part::<gtk::Button>(&dialog, "archive-password-cancel")
        .emit_clicked();
    h.wait("dialog cancelled", &|| h.dialog().is_none());
    Harness::pump(Duration::from_millis(500));
    assert!(!crate::viewer::viewer_integration::inline_viewer_active(
        &h.window
    ));
    assert_eq!(h.location(), at(&archive, ""), "the panel stays usable");
    h.select("b.txt");
    h.select("a.txt");
    h.press(&["F3"]);
    let dialog = h.wait_dialog();
    assert!(!h.wrong_shown(&dialog), "a cancelled password is forgotten");
    h.unlock(&dialog, SEVEN_ZIP_PASSWORD);
    h.wait("dialog closed", &|| h.dialog().is_none());
    h.wait("viewer shows the member", &|| {
        h.viewer_text().contains("alpha secret")
    });
    h.close_viewer();

    // F5 copies a member out; after forgetting, the job asks again (wrong, then right).
    let forget = || {
        gio::prelude::ActionGroupExt::activate_action(&h.window, "forget-archive-passwords", None);
        Harness::pump(Duration::from_millis(300));
    };
    forget();
    h.select("a.txt");
    h.window.focus_active_panel();
    h.press(&["F5"]);
    h.wait("copy dialog", &|| h.window.operations().test_has_form());
    Harness::pump(Duration::from_millis(500));
    h.press(&["Return"]);
    let dialog = h.wait_dialog();
    h.unlock(&dialog, SEVEN_ZIP_WRONG);
    h.wait("wrong password shown", &|| h.wrong_shown(&dialog));
    h.unlock(&dialog, SEVEN_ZIP_PASSWORD);
    let copied = h.work.join("a.txt");
    h.wait("copied member", &|| {
        std::fs::read_to_string(&copied).is_ok_and(|text| text == "alpha secret\n")
    });

    // Alt+F9 unpacks the selected member; Alt+Shift+F9 tests the archive.
    forget();
    h.select("b.txt");
    h.press(&["Alt_L+F9"]);
    h.wait("unpack dialog", &|| h.window.operations().test_has_form());
    Harness::pump(Duration::from_millis(500));
    h.press(&["Return"]);
    let dialog = h.wait_dialog();
    h.unlock(&dialog, SEVEN_ZIP_PASSWORD);
    let unpacked = h.work.join("b.txt");
    h.wait("unpacked member", &|| {
        std::fs::read_to_string(&unpacked).is_ok_and(|text| text == "beta secret\n")
    });
    forget();
    h.press(&["Alt_L+Shift_L+F9"]);
    let dialog = h.wait_dialog();
    h.unlock(&dialog, SEVEN_ZIP_WRONG);
    h.wait("wrong password shown", &|| h.wrong_shown(&dialog));
    h.unlock(&dialog, SEVEN_ZIP_PASSWORD);
    h.wait("test finished", &|| h.dialog().is_none());
    Harness::pump(Duration::from_millis(800));
    assert!(
        h.dialog().is_none(),
        "the remembered password is not asked again"
    );

    // No password in the session, the configuration or their files.
    let mut session = lcmd_core::WindowSession::default();
    crate::application::capture_session(&h.window, &mut session);
    let session = format!("{session:?}");
    let mut files = vec![session];
    for entry in std::fs::read_dir(h.work.parent().unwrap().join("config"))
        .unwrap()
        .flatten()
    {
        files.push(std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    for text in files {
        for password in [SEVEN_ZIP_PASSWORD, SEVEN_ZIP_WRONG] {
            assert!(!text.contains(password), "{password} found in {text}");
        }
    }
}

/// Test archive (Alt+Shift+F9) of a disk image with encrypted ext4 folders
/// (fscrypt) asks for each folder's passphrase in a dialog that names a
/// folder, not a volume, and whose skip button reads "Skip this folder".
#[test]
#[ignore = "GUI test: needs a display, run in its own process"]
fn encrypted_folders_of_disk_images_are_named_as_folders_in_the_job_dialog() {
    let Some(h) = Harness::new("fscryptjobpassword") else {
        return;
    };
    let mut image = Vec::new();
    std::io::Read::read_to_end(
        &mut lcmd_core::vfs::archive::Codec::Zstd
            .decoder(Box::new(std::io::Cursor::new(
                include_bytes!("../../../../lcmd-formats/tests/fixtures/vdisk/ext-fscrypt.img.zst")
                    .to_vec(),
            )))
            .unwrap(),
        &mut image,
    )
    .unwrap();
    std::fs::write(h.work.join("home.img"), image).unwrap();
    h.window.dispatch(Msg::Navigate(Location::local(&h.work)));
    h.wait("image listed", &|| {
        h.names().contains(&"home.img".to_owned())
    });
    h.select("home.img");
    h.press(&["Alt_L+Shift_L+F9"]);
    // lblk32, lblk64, v1 and v2 ask in turn; each is skipped.
    for _ in 0..4 {
        let dialog = h.wait_dialog();
        let body = h
            .part::<gtk::Label>(&dialog, "archive-password-body")
            .label();
        assert!(
            body.contains("folder") && body.contains("home.img") && !body.contains("volume"),
            "{body}"
        );
        let skip = h.part::<gtk::Button>(&dialog, "archive-password-skip");
        assert_eq!(skip.label().as_deref(), Some("Skip this folder"));
        skip.emit_clicked();
        h.wait("dialog closed", &|| {
            h.dialog().is_none_or(|open| open != dialog)
        });
    }
    Harness::pump(Duration::from_millis(800));
    assert!(h.dialog().is_none(), "every folder asked once");
}

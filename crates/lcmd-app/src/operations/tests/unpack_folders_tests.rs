//! GUI tests of "Put each archive in its own folder" of the Unpack dialog.
//! Ignored: each runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    right: PathBuf,
    directory: PathBuf,
    _app: libadwaita::Application,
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

fn part<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, name: &str) -> Option<T> {
    descendants(root.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<T>().ok())
}

/// Runs 7-Zip in `directory`; `false` when it is not installed.
fn seven_zip(directory: &Path, arguments: &[&str]) -> bool {
    Command::new("7z")
        .current_dir(directory)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn zip(path: &Path, member: &str) {
    crate::tests::test_input::write_zip(path, &[(member, member)]);
}

impl Harness {
    /// The left panel shows the folder `fill` filled, the right one `target`.
    fn new(id: &str, names: &[&str], fill: impl FnOnce(&Path, &Path)) -> Self {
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
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("source");
        let right = directory.join("target");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        fill(&left, &right);
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 750);
        window.present();
        let harness = Self {
            window,
            left,
            right,
            directory,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("left listing", &|| {
            let entries = harness.window.panel(Side::Left).entries();
            names
                .iter()
                .all(|name| entries.iter().any(|entry| entry.name == *name))
        });
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
        harness
    }

    #[allow(clippy::unused_self)]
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

    fn mark_all(&self) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, "mark-all", None);
        pump(Duration::from_millis(200));
    }

    fn select(&self, name: &str) {
        let panel = self.window.panel(self.window.active());
        let selection = panel.selection();
        self.wait(name, &|| {
            panel.entries().iter().any(|entry| entry.name == name)
        });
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
        pump(Duration::from_millis(200));
    }

    fn form(&self) -> libadwaita::Dialog {
        self.window.operations().test_form().expect("unpack dialog")
    }

    fn open(&self) {
        self.window.operations().unpack();
        self.wait("unpack dialog", &|| {
            self.window.operations().test_has_form()
        });
        pump(Duration::from_millis(300));
    }

    fn check(&self) -> Option<gtk::CheckButton> {
        part(&self.form(), "unpack-own-folder")
    }

    fn line(&self) -> String {
        part::<gtk::Label>(&self.form(), "unpack-destination")
            .expect("destination line")
            .label()
            .into()
    }

    fn type_target(&self, folder: &Path) {
        part::<gtk::Entry>(&self.form(), "unpack-target")
            .expect("target")
            .set_text(folder.to_str().unwrap());
    }

    fn extract(&self) {
        self.window.operations().test_submit_form("Unpack");
        self.wait("dialog closed", &|| {
            !self.window.operations().test_has_form()
        });
    }

    fn finish(&self) {
        self.wait("jobs done", &|| self.window.operations().test_jobs_idle());
        pump(Duration::from_millis(300));
    }

    fn cursor(&self, side: Side) -> Option<String> {
        self.window
            .panel(side)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    fn remembered(&self) -> bool {
        self.window.config_snapshot().file_ops.unpack_own_folder
    }

    /// Light and dark, wide and 360 px screenshots of the dialog, when
    /// `LCMD_SHOT_DIR` is set.
    fn shoot(&self, name: &str) {
        let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
            return;
        };
        for width in [1100, 360] {
            self.window.set_default_size(width, 750);
            for (scheme_name, scheme) in [
                ("light", libadwaita::ColorScheme::ForceLight),
                ("dark", libadwaita::ColorScheme::ForceDark),
            ] {
                libadwaita::StyleManager::default().set_color_scheme(scheme);
                pump(Duration::from_millis(900));
                crate::devtools::window_texture(&self.window)
                    .expect("window texture")
                    .save_to_png(dir.join(format!("{name}-{width}-{scheme_name}.png")))
                    .unwrap();
            }
        }
        libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
        self.window.set_default_size(1100, 750);
        pump(Duration::from_millis(500));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// "File already exists" says what is in the archive and what is there.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_member_that_is_there_is_described_like_the_existing_file() {
    let h = Harness::new("unpackconflict", &["a.zip"], |left, right| {
        zip(&left.join("a.zip"), "member.txt");
        std::fs::write(right.join("member.txt"), "mine").unwrap();
    });
    h.select("a.zip");
    h.open();
    h.extract();
    let question = || h.window.operations().test_question();
    h.wait("the question", &|| question().is_some());
    pump(Duration::from_millis(300));
    let shown = question().unwrap();
    let texts: Vec<String> = descendants(shown.upcast_ref())
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
        .map(|label| label.text().into())
        .collect();
    let holds = |text: &str| texts.iter().any(|shown| shown.contains(text));
    assert!(!holds("Metadata unavailable"), "{texts:?}");
    // Its content is its name.
    assert!(holds("10 B"), "{texts:?}");
    assert!(holds("4 B"), "{texts:?}");
    assert!(holds("a.zip!member.txt"), "{texts:?}");
    h.shoot("unpack-exists");
    shown.emit_by_name::<()>("response", &[&"skip"]);
    shown.close();
    h.finish();
    assert_eq!(
        std::fs::read_to_string(h.right.join("member.txt")).unwrap(),
        "mine"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn several_archives_go_into_folders_of_their_own_only_when_asked() {
    let h = Harness::new(
        "unpackfolders",
        &["a.zip", "kept.zip", "taken.zip"],
        |left, right| {
            zip(&left.join("a.zip"), "from-zip");
            zip(&left.join("kept.zip"), "new");
            zip(&left.join("taken.zip"), "inside");
            // A second `a`, of another type, where 7-Zip is installed.
            std::fs::write(left.join("from-7z"), "7").unwrap();
            seven_zip(left, &["a", "a.7z", "from-7z"]);
            std::fs::remove_file(left.join("from-7z")).unwrap();
            std::fs::create_dir(right.join("kept")).unwrap();
            std::fs::write(right.join("kept").join("old"), "old").unwrap();
            std::fs::write(right.join("taken"), "a file").unwrap();
        },
    );
    let seven = h.left.join("a.7z").exists();
    let archives = if seven { 4 } else { 3 };

    // Off at first: everything goes into the destination itself.
    h.mark_all();
    h.open();
    let check = h.check().expect("the option");
    assert!(!check.is_active());
    assert_eq!(
        h.line(),
        format!("The contents go into {}", h.right.display())
    );
    let plain = h.directory.join("plain");
    h.type_target(&plain);
    assert_eq!(
        h.line(),
        format!("The contents go into {}", plain.display())
    );
    h.extract();
    h.finish();
    let mut expected = vec!["from-zip", "inside", "new"];
    if seven {
        expected.insert(0, "from-7z");
    }
    assert_eq!(names_in(&plain), expected);
    assert!(!h.remembered());

    // On: a folder each, the colliding names numbered, an existing folder used.
    h.mark_all();
    h.open();
    h.check().unwrap().set_active(true);
    assert!(h.line().starts_with("For example "), "{}", h.line());
    assert!(
        h.line()
            .ends_with(&format!("and {} more folders", archives - 1)),
        "{}",
        h.line()
    );
    h.shoot("unpack-several");
    h.extract();
    h.finish();
    let mut expected = vec!["a", "kept", "taken", "taken (2)"];
    if seven {
        expected.insert(1, "a (2)");
    }
    assert_eq!(names_in(&h.right), expected);
    assert_eq!(names_in(&h.right.join("kept")), ["new", "old"]);
    assert_eq!(names_in(&h.right.join("taken (2)")), ["inside"]);
    if seven {
        // Which of the two comes first is the panel's order: `a.7z`, `a.zip`.
        assert_eq!(names_in(&h.right.join("a")), ["from-7z"]);
        assert_eq!(names_in(&h.right.join("a (2)")), ["from-zip"]);
    }

    // The choice is remembered, in state.toml.
    assert!(h.remembered());
    let state = std::fs::read_to_string(h.directory.join("config").join("state.toml")).unwrap();
    assert!(state.contains("unpack_own_folder = true"), "{state}");
    h.mark_all();
    h.open();
    assert!(h.check().unwrap().is_active());
    h.window.operations().close_form_for_test();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn one_archive_gets_its_folder_selected_and_members_get_no_option() {
    let h = Harness::new("unpackonefolder", &["photos.zip"], |left, _| {
        zip(&left.join("photos.zip"), "one.jpg");
    });
    h.select("photos.zip");
    h.open();
    let check = h.check().expect("the option");
    h.wait("right listing", &|| {
        h.window.panel(Side::Right).entries().is_empty()
    });
    check.set_active(true);
    let folder = h.right.join("photos");
    assert_eq!(
        h.line(),
        format!("The contents go into {}", folder.display())
    );
    // The line follows what is typed.
    let other = h.directory.join("other");
    h.type_target(&other);
    assert_eq!(
        h.line(),
        format!("The contents go into {}", other.join("photos").display())
    );
    h.type_target(&h.right);
    h.shoot("unpack-one");
    h.extract();
    h.finish();
    assert_eq!(names_in(&folder), ["one.jpg"]);
    h.wait("new folder under the cursor", &|| {
        h.cursor(Side::Right).as_deref() == Some("photos")
    });
    assert_eq!(h.window.active(), Side::Left, "the source stays active");

    // Members inside an archive: no option, even though it is remembered.
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(h.left.join("photos.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    h.select("one.jpg");
    h.open();
    assert!(h.check().is_none());
    assert!(part::<gtk::Label>(&h.form(), "unpack-destination").is_none());
    h.window.operations().close_form_for_test();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_wrong_password_leaves_no_folder() {
    let h = Harness::new("unpackfolderpassword", &[], |left, _| {
        std::fs::write(left.join("secret.txt"), "secret").unwrap();
        seven_zip(
            left,
            &["a", "-psesame", "-tzip", "locked.zip", "secret.txt"],
        );
        std::fs::remove_file(left.join("secret.txt")).unwrap();
    });
    if !h.left.join("locked.zip").exists() {
        return;
    }
    h.select("locked.zip");
    h.open();
    h.check().unwrap().set_active(true);
    let target = h.directory.join("missing");
    h.type_target(&target);
    h.extract();
    let dialog = || {
        h.window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == "archive-password-dialog")
    };
    h.wait("password dialog", &|| dialog().is_some());
    let asked = dialog().unwrap();
    part::<gtk::PasswordEntry>(&asked, "archive-password-entry")
        .unwrap()
        .set_text("wrong");
    part::<gtk::Button>(&asked, "archive-password-unlock")
        .unwrap()
        .emit_clicked();
    h.wait("asked again", &|| {
        dialog().is_some_and(|dialog| {
            part::<gtk::Label>(&dialog, "archive-password-error")
                .is_some_and(|label| label.is_visible())
        })
    });
    part::<gtk::Button>(&dialog().unwrap(), "archive-password-cancel")
        .unwrap()
        .emit_clicked();
    h.finish();
    assert!(!target.exists(), "no empty folder is left");
    assert_eq!(names_in(&h.right), Vec::<String>::new());
}

//! GUI tests of "Open with other application…": the command, the chooser
//! (ordering, filtering, keyboard), launching a fake desktop application,
//! "Always use" and the menu entry for files nothing is registered for.
//! Ignored: each must run in its own process on an isolated X11 display with
//! isolated XDG directories (`tools/test-in-container.sh --ignored`).

#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Entry, Location, Side};
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        let data = std::env::var("XDG_DATA_HOME")
            .expect("XDG_DATA_HOME: run through tools/test-in-container.sh");
        let config_home = std::env::var("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME");
        assert!(
            data.starts_with("/tmp") && config_home.starts_with("/tmp"),
            "XDG directories must be isolated"
        );
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // A fake application registered for text/plain; it records its
        // arguments. Installed before anything lists applications.
        let applications = Path::new(&data).join("applications");
        std::fs::create_dir_all(&applications).unwrap();
        let script = root.join("fake-open.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n",
                root.join("marker").display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(
            applications.join("lcmd-fake.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName=Lcmd Fake App\nExec={} %F\nMimeType=text/plain;\n",
                script.display()
            ),
        )
        .unwrap();
        std::fs::write(
            applications.join("mimeinfo.cache"),
            "[MIME Cache]\ntext/plain=lcmd-fake.desktop;\n",
        )
        .unwrap();

        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        for name in ["bbb.txt", "ccc.txt", "thing.lcmdzzz"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        std::fs::create_dir_all(left.join("aaa")).unwrap();
        std::fs::create_dir_all(right.join("aaa")).unwrap();
        std::fs::write(right.join("ddd.txt"), "ddd").unwrap();
        std::fs::write(root.join("config").join("lcmd.toml"), "").unwrap();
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
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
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
    fn press(keys: &[&str]) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/send_keys_x11.py");
        let status = std::process::Command::new("python3")
            .arg(script)
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn entry(&self, name: &str) -> Entry {
        self.wait(&format!("{name} listed"), &|| {
            self.window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == name)
        });
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| (**entry).clone())
            .unwrap()
    }

    fn select(&self, name: &str) {
        let entry = self.entry(name);
        self.window
            .panel(Side::Left)
            .select_location(&entry.location);
        Self::pump(Duration::from_millis(100));
    }

    fn open_chooser(&self) -> adw::Dialog {
        gio::prelude::ActionGroupExt::activate_action(&self.window, "open-with-other", None);
        self.wait("chooser open", &|| {
            Self::dialog().is_some_and(|d| d.is_mapped())
        });
        Self::pump(Duration::from_millis(300));
        Self::dialog().unwrap()
    }

    fn dialog() -> Option<adw::Dialog> {
        crate::launch::open_with::OPEN_CHOOSER.with(|slot| slot.borrow().as_ref()?.upgrade())
    }

    fn marker(&self) -> PathBuf {
        self.root.join("marker")
    }

    /// Whether the fake application has written `text`: the marker file
    /// exists before the script has written into it.
    fn marker_contains(&self, text: &str) -> bool {
        std::fs::read_to_string(self.marker()).is_ok_and(|written| written.contains(text))
    }

    fn mimeapps(&self) -> String {
        let home = std::env::var("XDG_CONFIG_HOME").unwrap();
        std::fs::read_to_string(Path::new(&home).join("mimeapps.list")).unwrap_or_default()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

use libadwaita as adw;

fn find(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if widget.widget_name() == name {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, name) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

fn widget(dialog: &adw::Dialog, name: &str) -> gtk::Widget {
    find(&dialog.child().expect("dialog content"), name)
        .unwrap_or_else(|| panic!("no widget named {name}"))
}

/// Titles of the rows the search leaves visible, in order.
fn visible_apps(dialog: &adw::Dialog) -> Vec<String> {
    let list = widget(dialog, "open-with-list")
        .downcast::<gtk::ListBox>()
        .unwrap();
    let mut titles = Vec::new();
    let mut index = 0;
    while let Some(row) = list.row_at_index(index) {
        if row.is_child_visible()
            && let Some(row) = row.downcast_ref::<adw::ActionRow>()
        {
            titles.push(row.title().to_string());
        }
        index += 1;
    }
    titles
}

fn search(dialog: &adw::Dialog, text: &str) {
    widget(dialog, "open-with-search")
        .downcast::<gtk::SearchEntry>()
        .unwrap()
        .set_text(text);
    Harness::pump(Duration::from_millis(300));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn chooser_filters_launches_and_sets_the_default() {
    let h = Harness::new("owdefault");
    h.select("bbb.txt");
    let dialog = h.open_chooser();
    // The registered application comes first, under "Recommended".
    let all = visible_apps(&dialog);
    assert_eq!(
        all.first().map(String::as_str),
        Some("Lcmd Fake App"),
        "{all:?}"
    );
    // Typing filters; a miss leaves nothing and nothing to open.
    search(&dialog, "zzqqxx");
    assert_eq!(visible_apps(&dialog), Vec::<String>::new());
    assert!(!widget(&dialog, "open-with-open").is_sensitive());
    search(&dialog, "fake app");
    assert_eq!(visible_apps(&dialog), ["Lcmd Fake App"]);
    assert!(widget(&dialog, "open-with-open").is_sensitive());
    // "Always use" for a text file sets the default for text/plain.
    let always = widget(&dialog, "open-with-always")
        .downcast::<adw::SwitchRow>()
        .unwrap();
    assert!(
        always.subtitle().unwrap_or_default().contains("default"),
        "{}",
        always.subtitle().unwrap_or_default()
    );
    always.set_active(true);
    widget(&dialog, "open-with-open")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    h.wait("the application ran", &|| h.marker_contains("bbb.txt"));
    h.wait("default written", &|| {
        h.mimeapps().contains("text/plain=lcmd-fake.desktop")
    });
    h.wait("chooser closed", &|| Harness::dialog().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn chooser_is_operable_from_the_keyboard() {
    let h = Harness::new("owkeys");
    h.select("ccc.txt");
    let dialog = h.open_chooser();
    // The search entry has the focus: type, Enter opens the match.
    Harness::press(&["f", "a", "k", "e"]);
    assert_eq!(visible_apps(&dialog), ["Lcmd Fake App"]);
    // Down moves into the list, Up back to the entry.
    Harness::press(&["Down"]);
    let list = widget(&dialog, "open-with-list");
    assert!(
        dialog.focus().is_some_and(|focus| focus.is_ancestor(&list)),
        "focus in the list"
    );
    Harness::press(&["Up"]);
    let entry = widget(&dialog, "open-with-search");
    assert!(
        dialog
            .focus()
            .is_some_and(|focus| focus.is_ancestor(&entry)),
        "focus back in the search entry"
    );
    // Escape clears the text first, then closes.
    Harness::press(&["Escape"]);
    assert!(Harness::dialog().is_some());
    Harness::press(&["Escape"]);
    h.wait("chooser closed by the second Escape", &|| {
        Harness::dialog().is_none()
    });
    // Enter in the entry opens the first match.
    let dialog = h.open_chooser();
    Harness::press(&["f", "a", "k", "e", "Return"]);
    h.wait("the application ran", &|| h.marker_contains("ccc.txt"));
    h.wait("chooser closed by Enter", &|| !dialog.is_mapped());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn custom_command_for_a_file_without_a_type_adds_an_association() {
    let h = Harness::new("owcustom");
    h.select("thing.lcmdzzz");
    let dialog = h.open_chooser();
    // Nothing is registered for the file, yet other applications are listed.
    assert!(
        visible_apps(&dialog)
            .iter()
            .any(|name| name == "Lcmd Fake App"),
        "{:?}",
        visible_apps(&dialog)
    );
    let custom = widget(&dialog, "open-with-custom")
        .downcast::<adw::EntryRow>()
        .unwrap();
    custom.set_text(&format!(
        "{} --custom",
        h.root.join("fake-open.sh").display()
    ));
    let always = widget(&dialog, "open-with-always")
        .downcast::<adw::SwitchRow>()
        .unwrap();
    always.set_active(true);
    custom.grab_focus();
    Harness::pump(Duration::from_millis(300));
    assert!(
        always
            .subtitle()
            .unwrap_or_default()
            .contains("Preferences"),
        "{}",
        always.subtitle().unwrap_or_default()
    );
    custom.emit_by_name::<()>("entry-activated", &[]);
    h.wait("the command ran", &|| {
        h.marker_contains("--custom") && h.marker_contains("thing.lcmdzzz")
    });
    let associations = h.window.config_snapshot().associations;
    assert_eq!(
        associations.first().map(|a| a.mask.as_str()),
        Some("(?i)*.lcmdzzz")
    );
    assert!(associations[0].command.contains("--custom"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_open_with_menu_always_offers_the_chooser() {
    let h = Harness::new("owmenu");
    for name in ["thing.lcmdzzz", "bbb.txt"] {
        let entry = h.entry(name);
        let menu = h.window.interactions().test_item_menu(&entry);
        let mut labels = Vec::new();
        collect_labels(menu.upcast_ref(), &mut labels);
        assert!(
            labels.iter().any(|l| l == "Open with other application…"),
            "{name}: {labels:?}"
        );
        assert!(
            labels.iter().any(|l| l == "Open with"),
            "{name}: {labels:?}"
        );
    }
    // The command is in the registry with a shortcut and the palette.
    let registry = lcmd_app::command_surfaces::registry();
    assert_eq!(
        registry.get("file.open-with").unwrap().default_accels,
        ["<Shift>F3"]
    );
}

fn collect_labels(model: &gio::MenuModel, out: &mut Vec<String>) {
    for index in 0..model.n_items() {
        if let Some(label) = model
            .item_attribute_value(index, "label", None)
            .and_then(|value| value.str().map(str::to_owned))
        {
            out.push(label);
        }
        for kind in [gio::MENU_LINK_SECTION, gio::MENU_LINK_SUBMENU] {
            if let Some(linked) = model.item_link(index, kind) {
                collect_labels(&linked, out);
            }
        }
    }
}

/// An application of the submenu gets the marked files, as the chooser does;
/// the file under the cursor alone when the marked ones are of another type.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_open_with_menu_opens_the_marked_files() {
    let h = Harness::new("owmarks");
    let launch = |name: &str| {
        let entry = h.entry(name);
        h.select(name);
        h.window.interactions().test_item_menu(&entry);
        gio::prelude::ActionGroupExt::activate_action(
            &h.window,
            "open-with",
            Some(&"lcmd-fake.desktop".to_variant()),
        );
    };
    h.select("bbb.txt");
    for _ in 0..2 {
        gio::prelude::ActionGroupExt::activate_action(&h.window, "mark-insert", None);
    }
    Harness::pump(Duration::from_millis(100));
    assert_eq!(h.window.operation_entries(Side::Left).len(), 2);
    launch("ccc.txt");
    h.wait("both marked files", &|| {
        h.marker_contains("bbb.txt") && h.marker_contains("ccc.txt")
    });

    std::fs::remove_file(h.marker()).unwrap();
    h.select("thing.lcmdzzz");
    gio::prelude::ActionGroupExt::activate_action(&h.window, "mark-insert", None);
    Harness::pump(Duration::from_millis(100));
    // Two text files and one of another type are marked now.
    launch("ccc.txt");
    h.wait("the file under the cursor", &|| {
        h.marker_contains("ccc.txt")
    });
    assert!(!h.marker_contains("bbb.txt"));
}

/// With `LCMD_SHOT_DIR` set, saves the chooser in both colour schemes.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn chooser_screenshots() {
    let h = Harness::new("owshots");
    h.select("bbb.txt");
    let dialog = h.open_chooser();
    for (scheme, name) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        Harness::pump(Duration::from_millis(500));
        let (Some(dir), Some(display)) = (
            std::env::var_os("LCMD_SHOT_DIR"),
            std::env::var_os("DISPLAY"),
        ) else {
            return;
        };
        let status = std::process::Command::new("import")
            .arg("-display")
            .arg(display)
            .args(["-window", "root"])
            .arg(Path::new(&dir).join(format!("open-with-{name}.png")))
            .status()
            .expect("import");
        assert!(status.success(), "screenshot failed");
    }
    dialog.close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn enter_on_a_type_without_default_application_opens_the_chooser() {
    let h = Harness::new("owfallback");
    crate::launch::launch_context::seam::take();
    crate::panel::interactions::launch_seam::set_unhandled(&[".lcmdzzz"]);
    // A file nothing is registered for: Enter shows the chooser, not an error.
    h.select("thing.lcmdzzz");
    h.window.panel(Side::Left).focus_list();
    Harness::press(&["Return"]);
    h.wait("chooser open", &|| {
        Harness::dialog().is_some_and(|d| d.is_mapped())
    });
    let dialog = Harness::dialog().unwrap();
    assert!(
        dialog.title().contains("thing.lcmdzzz"),
        "{}",
        dialog.title()
    );
    assert!(
        crate::launch::launch_context::seam::take().is_empty(),
        "nothing was launched"
    );
    Harness::press(&["Escape"]);
    h.wait("chooser closed", &|| Harness::dialog().is_none());
    // A type with a registered application launches it, with no chooser.
    h.select("bbb.txt");
    h.window.panel(Side::Left).focus_list();
    Harness::press(&["Return"]);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(
        crate::launch::launch_context::seam::take().len(),
        1,
        "one launch"
    );
    assert!(Harness::dialog().is_none(), "no chooser for a handled type");
}

/// A chosen application and a typed command are started once their program
/// and the files answer.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn starting_from_the_chooser_waits_off_the_main_thread() {
    use std::sync::atomic::Ordering;

    use crate::operations::destination::HOLD;

    let h = Harness::new("owslow");
    h.select("bbb.txt");
    let dialog = h.open_chooser();
    search(&dialog, "fake app");
    HOLD.store(true, Ordering::Relaxed);
    widget(&dialog, "open-with-open")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    Harness::pump(Duration::from_millis(1000));
    let early = h.marker().exists();
    HOLD.store(false, Ordering::Relaxed);
    assert!(!early, "the application was started without the answer");
    h.wait("the application ran", &|| h.marker_contains("bbb.txt"));
    std::fs::remove_file(h.marker()).unwrap();

    h.wait("chooser closed", &|| Harness::dialog().is_none());
    Harness::pump(Duration::from_millis(300));
    h.select("ccc.txt");
    let dialog = h.open_chooser();
    let custom = widget(&dialog, "open-with-custom")
        .downcast::<adw::EntryRow>()
        .unwrap();
    custom.set_text(&format!(
        "{} --custom",
        h.root.join("fake-open.sh").display()
    ));
    Harness::pump(Duration::from_millis(300));
    HOLD.store(true, Ordering::Relaxed);
    custom.emit_by_name::<()>("entry-activated", &[]);
    Harness::pump(Duration::from_millis(1000));
    let early = h.marker().exists();
    HOLD.store(false, Ordering::Relaxed);
    assert!(!early, "the command was started without the answer");
    h.wait("the command ran", &|| h.marker_contains("ccc.txt"));
}

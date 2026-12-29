//! GUI tests of "Open with…" in the launch rules: picking the application in
//! Preferences, Enter on a matching file (local and inside an archive) and an
//! application that is gone. The applications are fake ones in the isolated
//! data folder that record their arguments; no real program is started.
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
use lcmd_core::{AppState, ConfigStore, LaunchAction, LaunchRule, Location, RuleKind, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: adw::Application,
}

impl Harness {
    /// A window on `root/left` with `desktop.toml` as `config` says; `{root}`
    /// in it stands for the test's folder.
    fn new(id: &str, size: (i32, i32), config: &str) -> Self {
        let data = std::env::var("XDG_DATA_HOME")
            .expect("XDG_DATA_HOME: run through tools/test-in-container.sh");
        let config_home = std::env::var("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME");
        assert!(
            data.starts_with("/tmp") && config_home.starts_with("/tmp"),
            "XDG directories must be isolated"
        );
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        for dir in [&left, &root.join("config"), &root.join("cache")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // The fake application and the fake command: one script that records
        // its arguments, one per line.
        let script = root.join("fake-open.sh");
        install(
            &script,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n",
                root.join("marker").display()
            ),
        );
        let applications = Path::new(&data).join("applications");
        std::fs::create_dir_all(&applications).unwrap();
        std::fs::write(
            applications.join("lcmd-fake.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName=Lcmd Fake App With A Rather Long Name\n\
                 Exec={} %F\nMimeType=text/plain;text/markdown;\n",
                script.display()
            ),
        )
        .unwrap();

        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        crate::archives::archive_open::seam::set_base(&root.join("cache").join("open"));
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        std::fs::write(
            root.join("config").join("desktop.toml"),
            config.replace("{root}", &root.display().to_string()),
        )
        .unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&left));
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
        window.set_default_size(size.0, size.1);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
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

    fn select(&self, name: &str) {
        let panel = self.window.panel(Side::Left);
        self.wait(&format!("{name} listed"), &|| {
            panel.entries().iter().any(|entry| entry.name == name)
        });
        let location = panel
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.location.clone())
            .unwrap();
        panel.select_location(&location);
        panel.focus_list();
        Self::pump(Duration::from_millis(100));
    }

    fn enter(&self, name: &str) {
        self.select(name);
        Self::press(&["Return"]);
    }

    fn marker(&self) -> String {
        std::fs::read_to_string(self.root.join("marker")).unwrap_or_default()
    }

    /// Waits for the fake program to record `text`, and forgets the record.
    fn opened(&self, text: &str) -> String {
        self.wait(&format!("{text} opened"), &|| {
            self.marker()
                .lines()
                .any(|line| line.ends_with(text) && self.marker().ends_with('\n'))
        });
        let recorded = self.marker();
        std::fs::remove_file(self.root.join("marker")).unwrap();
        recorded
    }

    fn rules(&self) -> Vec<LaunchRule> {
        self.window.config_snapshot().programs.rules
    }

    fn chooser() -> Option<adw::Dialog> {
        crate::launch::open_with::OPEN_CHOOSER.with(|slot| slot.borrow().as_ref()?.upgrade())
    }

    fn wait_chooser(&self) -> adw::Dialog {
        self.wait("chooser open", &|| {
            Self::chooser().is_some_and(|dialog| dialog.is_mapped())
        });
        Self::pump(Duration::from_millis(300));
        Self::chooser().unwrap()
    }

    fn close_chooser(&self, dialog: &adw::Dialog) {
        dialog.close();
        self.wait("chooser closed", &|| Self::chooser().is_none());
        Self::pump(Duration::from_millis(300));
    }

    /// Picks the fake application in the open chooser.
    fn pick_fake(&self, dialog: &adw::Dialog) {
        named::<gtk::SearchEntry>(dialog, "open-with-search").set_text("lcmd fake");
        Self::pump(Duration::from_millis(400));
        named::<gtk::Button>(dialog, "open-with-open").emit_clicked();
        self.wait("chooser closed", &|| Self::chooser().is_none());
        Self::pump(Duration::from_millis(300));
    }

    /// The text of the toasts on screen.
    fn toasts(&self) -> String {
        all(self.window.upcast_ref())
            .iter()
            .filter(|widget| widget.css_name() == "toast")
            .flat_map(all)
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| label.text().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Writes an executable file (through `install`, so that no open write handle
/// of this process makes the exec fail with "text file busy").
fn install(path: &Path, content: &str) {
    let staging = path.with_extension("staging");
    std::fs::write(&staging, content).unwrap();
    let status = std::process::Command::new("install")
        .args(["-m", "755"])
        .args([&staging, path])
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::remove_file(staging).unwrap();
}

fn all(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = vec![root.clone()];
    let mut child = root.first_child();
    while let Some(current) = child {
        found.extend(all(&current));
        child = current.next_sibling();
    }
    found
}

fn named<T: IsA<gtk::Widget>>(dialog: &adw::Dialog, name: &str) -> T {
    all(dialog.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<T>().ok())
        .unwrap_or_else(|| panic!("no widget named {name}"))
}

/// The widgets of the last rule row of the Preferences page.
struct RuleRow {
    row: adw::ActionRow,
    mask: gtk::Entry,
    kind: gtk::DropDown,
    action: gtk::DropDown,
    application: gtk::Button,
}

fn last_rule(page: &gtk::Widget) -> RuleRow {
    let row = all(page)
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::ActionRow>().ok())
        .rfind(|row| row.title().starts_with("Rule "))
        .expect("a rule row");
    let widgets = all(row.upcast_ref());
    let dropdown = |tooltip: &str| {
        widgets
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::DropDown>())
            .find(|dropdown| dropdown.tooltip_text().as_deref() == Some(tooltip))
            .expect(tooltip)
            .clone()
    };
    let kind = dropdown("Kind of file");
    let action = dropdown("What Enter does");
    let mask = widgets
        .iter()
        .find_map(|widget| widget.downcast_ref::<gtk::Entry>())
        .expect("mask")
        .clone();
    let application = widgets
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Button>())
        .find(|button| button.widget_name() == "launch-rule-application")
        .expect("application button")
        .clone();
    RuleRow {
        row,
        mask,
        kind,
        action,
        application,
    }
}

fn add_rule(page: &gtk::Widget) {
    all(page)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.label().as_deref() == Some("Add rule"))
        .expect("add button")
        .emit_clicked();
    Harness::pump(Duration::from_millis(300));
}

fn index_of<T: PartialEq>(items: &[T], item: &T) -> u32 {
    u32::try_from(items.iter().position(|other| other == item).unwrap()).unwrap()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_application_of_a_rule_is_picked_in_preferences() {
    let h = Harness::new("orprefs", (1000, 800), "");
    let (close, page) = crate::settings::test_open_general(&h.window);
    Harness::pump(Duration::from_millis(600));
    let defaults = h.rules().len();
    add_rule(&page);
    let rule = last_rule(&page);
    assert!(!rule.application.is_visible());

    // "Any file" offers two actions and warns while the mask is empty.
    rule.kind
        .set_selected(index_of(&RuleKind::ALL, &RuleKind::AnyFile));
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.rules()[defaults].kind, RuleKind::AnyFile);
    assert_eq!(h.rules()[defaults].action, LaunchAction::Open);
    assert_eq!(rule.action.model().unwrap().n_items(), 2);
    assert_eq!(rule.action.selected(), 0);
    let warning = "Matches every file, programs too";
    assert_eq!(rule.row.subtitle().unwrap_or_default(), warning);
    rule.mask.set_text("*.md");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(rule.row.subtitle().unwrap_or_default(), "");

    // "Open with…" opens the chooser; cancelling puts the former action back.
    rule.action.set_selected(1);
    let dialog = h.wait_chooser();
    assert_eq!(dialog.title(), "Choose application");
    assert!(!named::<adw::SwitchRow>(&dialog, "open-with-always").is_visible());
    assert_eq!(h.rules()[defaults].action, LaunchAction::Open);
    h.close_chooser(&dialog);
    assert_eq!(rule.action.selected(), 0);
    assert_eq!(h.rules()[defaults].action, LaunchAction::Open);
    assert!(!rule.application.is_visible());

    // Picking stores the desktop id; nothing is opened or made a default.
    rule.action.set_selected(1);
    let dialog = h.wait_chooser();
    h.pick_fake(&dialog);
    let stored = h.rules()[defaults].clone();
    assert_eq!(stored.action, LaunchAction::OpenWith);
    assert_eq!(stored.app, "lcmd-fake.desktop");
    assert_eq!(stored.command, "");
    assert_eq!(rule.action.selected(), 1);
    assert!(rule.application.is_visible());
    assert_eq!(
        rule.application.tooltip_text().unwrap(),
        "Lcmd Fake App With A Rather Long Name"
    );
    assert_eq!(h.marker(), "");
    assert_eq!(h.window.config_snapshot().associations.len(), 0);
    let mimeapps = Path::new(&std::env::var("XDG_CONFIG_HOME").unwrap()).join("mimeapps.list");
    assert!(!mimeapps.exists(), "no default was set");

    // The button changes it: a command this time. One that would run the file
    // itself is not taken.
    rule.application.emit_clicked();
    let dialog = h.wait_chooser();
    let custom = named::<adw::EntryRow>(&dialog, "open-with-custom");
    named::<gtk::SearchEntry>(&dialog, "open-with-search").set_text("nothing matches this");
    Harness::pump(Duration::from_millis(400));
    custom.set_text("%f");
    custom.grab_focus();
    Harness::pump(Duration::from_millis(300));
    assert!(!named::<gtk::Button>(&dialog, "open-with-open").is_sensitive());
    custom.set_text("viewer --read %f");
    Harness::pump(Duration::from_millis(100));
    custom.emit_by_name::<()>("entry-activated", &[]);
    h.wait("chooser closed", &|| Harness::chooser().is_none());
    Harness::pump(Duration::from_millis(300));
    let stored = h.rules()[defaults].clone();
    assert_eq!(
        (stored.app.as_str(), stored.command.as_str()),
        ("", "viewer --read %f")
    );
    assert_eq!(rule.application.tooltip_text().unwrap(), "viewer --read %f");

    // Selecting without touching anything keeps the command.
    rule.application.emit_clicked();
    let dialog = h.wait_chooser();
    named::<gtk::Button>(&dialog, "open-with-open").emit_clicked();
    h.wait("chooser closed", &|| Harness::chooser().is_none());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.rules()[defaults], stored);

    let saved = std::fs::read_to_string(h.root.join("config").join("desktop.toml")).unwrap();
    assert!(saved.contains("kind = \"any-file\""), "{saved}");
    assert!(saved.contains("action = \"open-with\""), "{saved}");
    assert!(saved.contains("command = \"viewer --read %f\""), "{saved}");
    close();
}

const ENTER_RULES: &str = r#"
[programs]
run_on_enter = false

[[programs.rules]]
kind = "any-file"
mask = "*.txt;*.tar;*.sh"
action = "open-with"
app = "lcmd-fake.desktop"

[[programs.rules]]
kind = "any-file"
mask = "*.log"
action = "open-with"
command = "'{root}/fake-open.sh' --log %f"

[[programs.rules]]
kind = "any-file"
mask = "*.gone"
action = "open-with"
app = "org.example.Gone.desktop"
"#;

#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::too_many_lines)]
fn enter_opens_matching_files_with_the_application_of_the_rule() {
    let h = Harness::new("orenter", (1100, 800), ENTER_RULES);
    let left = h.root.join("left");
    std::fs::write(left.join("notes.txt"), "notes").unwrap();
    std::fs::write(left.join("a {} %f.log"), "log").unwrap();
    std::fs::write(left.join("lost.gone"), "gone").unwrap();
    install(
        &left.join("job.sh"),
        &format!("#!/bin/sh\necho ran > '{}'\n", h.root.join("ran").display()),
    );
    std::fs::create_dir_all(left.join("folder.txt")).unwrap();
    // A script by its content: asked about, where a plain text would open
    // at once.
    std::fs::write(h.root.join("inner.txt"), "#!/bin/sh\n").unwrap();
    let tar = std::process::Command::new("tar")
        .arg("-C")
        .arg(&h.root)
        .arg("-cf")
        .arg(left.join("box.tar"))
        .arg("inner.txt")
        .status()
        .unwrap();
    assert!(tar.success());
    crate::launch::launch_context::seam::take();

    // An installed application gets the file.
    h.enter("notes.txt");
    let recorded = h.opened("notes.txt");
    assert_eq!(recorded, format!("{}\n", left.join("notes.txt").display()));
    // Not the default application too.
    assert_eq!(crate::launch::launch_context::seam::take().len(), 0);

    // Shift+Enter skips the rules: the default application.
    h.select("notes.txt");
    Harness::press(&["Shift_L+Return"]);
    h.wait("the default launch", &|| {
        !crate::launch::launch_context::seam::take().is_empty()
    });
    assert_eq!(h.marker(), "");

    // Running programs is off: the script is opened, not run.
    h.enter("job.sh");
    h.opened("job.sh");
    assert!(!h.root.join("ran").exists());

    // A command gets the name as one argument, whatever it holds.
    h.enter("a {} %f.log");
    let recorded = h.opened(".log");
    assert_eq!(
        recorded,
        format!("--log\n{}\n", left.join("a {} %f.log").display())
    );

    // Folders and browsed archives are not touched by the rules.
    h.enter("folder.txt");
    h.wait("in the folder", &|| {
        h.window.location(Side::Left) == Location::local(left.join("folder.txt"))
    });
    h.window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(&left)));
    h.enter("box.tar");
    h.wait("in the archive", &|| {
        matches!(h.window.location(Side::Left), Location::Archive { .. })
    });
    assert_eq!(h.marker(), "");

    // A member of the archive: extracted, then opened by the rule.
    h.enter("inner.txt");
    let mut question = None;
    let shown = RefCell::new(&mut question);
    h.wait("the question", &|| {
        let taken = crate::archives::archive_open::seam::take_dialog();
        let found = taken.is_some();
        if found {
            **shown.borrow_mut() = taken;
        }
        found
    });
    let question = question.unwrap();
    assert!(
        question.body().contains("launch rule"),
        "{}",
        question.body()
    );
    question.emit_by_name::<()>("response", &[&"open"]);
    question.close();
    let recorded = h.opened("inner.txt");
    assert!(
        recorded.starts_with(&h.root.join("cache").display().to_string()),
        "{recorded}"
    );
    h.window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(&left)));

    // An application that is gone: named, never replaced, chosen again.
    crate::launch::launch_context::seam::take();
    h.enter("lost.gone");
    h.wait("the notice", &|| {
        h.toasts()
            .contains("The application org.example.Gone is not installed")
    });
    assert_eq!(h.marker(), "");
    assert_eq!(crate::launch::launch_context::seam::take().len(), 0);
    assert!(Harness::chooser().is_none());
    let choose = all(h.window.upcast_ref())
        .into_iter()
        .filter(|widget| widget.css_name() == "toast")
        .flat_map(|toast| all(&toast))
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.label().as_deref() == Some("Choose application"))
        .expect("button of the notice");
    choose.emit_clicked();
    let dialog = h.wait_chooser();
    h.pick_fake(&dialog);
    h.opened("lost.gone");
    assert_eq!(h.rules()[2].app, "lcmd-fake.desktop");

    // Preferences says which application is missing.
    let mut rules = h.rules();
    rules[2].app = "org.example.Gone.desktop".into();
    h.window
        .save_config_setting("programs.rules", &rules)
        .unwrap();
    let (close, page) = crate::settings::test_open_general(&h.window);
    Harness::pump(Duration::from_millis(600));
    assert_eq!(
        last_rule(&page).application.tooltip_text().unwrap(),
        "org.example.Gone (missing)"
    );
    close();
}

/// With `LCMD_SHOT_DIR` set, saves pictures of the rules in both colour
/// schemes; in any case the rows fit the window.
fn rows_fit_and_are_pictured(id: &str, size: (i32, i32), label: &str) {
    let h = Harness::new(id, size, ENTER_RULES);
    let mut rules = h.rules();
    rules.push(LaunchRule {
        kind: RuleKind::AnyFile,
        action: LaunchAction::Open,
        ..LaunchRule::default()
    });
    h.window
        .save_config_setting("programs.rules", &rules)
        .unwrap();
    let (close, page) = crate::settings::test_open_general(&h.window);
    Harness::pump(Duration::from_millis(800));
    // A narrow Preferences window starts on the list of sections.
    if let Some(split) = page
        .ancestor(adw::NavigationSplitView::static_type())
        .and_downcast::<adw::NavigationSplitView>()
    {
        split.set_show_content(true);
        Harness::pump(Duration::from_millis(800));
    }
    // Only the launch rules: other groups of Preferences need more than 360 px
    // ("New bookmark" 564), which would widen the page under them.
    all(h.window.upcast_ref())
        .into_iter()
        .filter(|widget| widget.has_css_class("preferences-search"))
        .flat_map(|bar| all(&bar))
        .find_map(|widget| widget.downcast::<gtk::SearchEntry>().ok())
        .expect("settings search")
        .set_text("launch rules");
    Harness::pump(Duration::from_millis(800));
    let scrolled = page.clone().downcast::<gtk::ScrolledWindow>().unwrap();
    let rows: Vec<adw::ActionRow> = all(&page)
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::ActionRow>().ok())
        .filter(|row| row.title().starts_with("Rule "))
        .collect();
    let content = scrolled.child().unwrap();
    let top = rows[0]
        .compute_bounds(&content)
        .map_or(0.0, |bounds| f64::from(bounds.y()));
    scrolled.vadjustment().set_value(top - 6.0);
    Harness::pump(Duration::from_millis(500));
    for row in &rows {
        let bounds = row.compute_bounds(&page).unwrap();
        assert!(
            bounds.x() >= 0.0 && f64::from(bounds.x() + bounds.width()) <= f64::from(size.0),
            "{}: {bounds:?} in {}",
            row.title(),
            page.width()
        );
    }
    for (scheme, name) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        Harness::pump(Duration::from_millis(500));
        let (Some(dir), Some(display)) = (
            std::env::var_os("LCMD_SHOT_DIR"),
            std::env::var_os("DISPLAY"),
        ) else {
            break;
        };
        let status = std::process::Command::new("import")
            .arg("-display")
            .arg(display)
            .args(["-window", "root"])
            .arg(Path::new(&dir).join(format!("open-rules-{label}-{name}.png")))
            .status()
            .expect("import");
        assert!(status.success(), "screenshot failed");
    }
    // The chooser over Preferences, picking only.
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
    let button = all(rows[0].upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.widget_name() == "launch-rule-application")
        .expect("application button");
    button.emit_clicked();
    let dialog = h.wait_chooser();
    assert_eq!(h.marker(), "");
    if let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) {
        Harness::pump(Duration::from_millis(500));
        let status = std::process::Command::new("import")
            .arg("-display")
            .arg(display)
            .args(["-window", "root"])
            .arg(Path::new(&dir).join(format!("open-rules-{label}-chooser.png")))
            .status()
            .expect("import");
        assert!(status.success(), "screenshot failed");
    }
    h.close_chooser(&dialog);
    close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn rule_rows_fit_a_wide_window() {
    rows_fit_and_are_pictured("orwide", (1100, 900), "wide");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn rule_rows_fit_a_window_360_wide() {
    rows_fit_and_are_pictured("ornarrow", (360, 720), "narrow");
}

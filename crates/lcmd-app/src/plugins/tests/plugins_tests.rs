//! GUI tests of the Plugins page and of turning plugins on and off, with the
//! Python test plugin of `crates/lcmd-plugin`. Ignored: each GUI test runs in
//! its own process on an isolated X11 display, with its own data folder.

// The parameters of the test methods are JSON `null`, which the app has no
// dependency to name.
#![allow(clippy::default_trait_access)]

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::plugins::{Origin, standard_folders};
use lcmd_core::vfs::CancelToken;
use lcmd_core::{AppState, ConfigStore, Location, Msg, PluginsConfig};
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::window::{LcmdWindow, WindowOptions};

pub(super) const ID: &str = "test.python";
pub(super) const NAME: &str = "<b>Boxes</b> & co";

/// A box with one file, as `test_plugin.py` reads it.
const BOX: &str =
    r#"{"members":[{"name":"a.txt","id":"1","size":5}],"data":{"1":{"text":"hello"}}}"#;

pub(super) fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[track_caller]
pub(super) fn pump_until(what: &str, predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !predicate() && Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

/// The user's plugin folder of this test process.
fn plugins_folder() -> PathBuf {
    let folder = standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path;
    assert!(
        std::env::var_os("XDG_DATA_HOME").is_some(),
        "GUI tests run with their own data folder (tools/test-in-container.sh)"
    );
    folder
}

pub(super) fn install(id: &str, manifest: &str, files: &[(&str, &str)]) -> PathBuf {
    let folder = plugins_folder().join(id);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("plugin.toml"), manifest).unwrap();
    for (name, text) in files {
        std::fs::write(folder.join(name), text).unwrap();
    }
    folder
}

fn install_boxes() -> PathBuf {
    install(
        ID,
        &format!(
            "id = \"{ID}\"\nname = \"{NAME}\"\nversion = \"1.0\"\nprotocol = 1\n\
             author = \"Ann <ann>\"\ndescription = \"Opens <i>boxes</i>.\"\n\
             [program]\ninterpreter = \"python3\"\nfile = \"test_plugin.py\"\n\
             [[provides]]\nkind = \"metadata\"\nid = \"facts\"\nname = \"Facts\"\n\
             suffixes = [\".facts\"]\n[[provides.fields]]\nid = \"text\"\n\
             label = \"Text\"\ntype = \"text\"\n\
             [[provides]]\nkind = \"filesystem\"\nscheme = \"own\"\nlabel = \"Own\"\n\
             [[provides]]\nkind = \"archive\"\ntype = \"box\"\nlabel = \"Box\"\n\
             suffixes = [\".box\"]\n"
        ),
        &[
            (
                "test_plugin.py",
                include_str!("../../../../lcmd-plugin/tests/python/test_plugin.py"),
            ),
            (
                "lcmd_plugin.py",
                include_str!("../../../../../plugins/python/lcmd_plugin.py"),
            ),
        ],
    )
}

pub(super) struct Harness {
    app: adw::Application,
    pub(super) store: Rc<RefCell<Option<ConfigStore>>>,
    pub(super) directory: PathBuf,
}

impl Harness {
    pub(super) fn new(name: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{name}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::create_dir_all(directory.join("files")).unwrap();
        std::fs::write(directory.join("files/a.box"), BOX).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            directory,
        }
    }

    fn files(&self) -> Location {
        Location::local(self.directory.join("files"))
    }

    pub(super) fn window(&self) -> LcmdWindow {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let window = LcmdWindow::new(
            &self.app,
            AppState::new(self.files(), self.files()),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: self.store.clone(),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        pump_until("listing", || !window.is_loading());
        pump(Duration::from_millis(300));
        window
    }

    fn plugins(&self) -> PluginsConfig {
        self.store
            .borrow()
            .as_ref()
            .unwrap()
            .config()
            .plugins
            .clone()
    }
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

pub(super) fn widgets<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut all = Vec::new();
    collect(root.upcast_ref(), &mut all);
    all.into_iter()
        .filter_map(|widget| widget.downcast().ok())
        .collect()
}

/// The open Preferences page "Plugins" of a window.
pub(super) struct PluginsPage {
    pub(super) close: Box<dyn Fn()>,
    root: gtk::Widget,
}

impl PluginsPage {
    pub(super) fn open(window: &LcmdWindow) -> Self {
        let (close, root) = crate::settings::test_open_page(window, "plugins");
        pump(Duration::from_millis(400));
        Self { close, root }
    }

    fn row(&self, title: &str) -> Option<adw::ExpanderRow> {
        widgets::<adw::ExpanderRow>(&self.root)
            .into_iter()
            .find(|row| row.title() == title)
    }

    #[track_caller]
    pub(super) fn switch(&self, title: &str) -> gtk::Switch {
        widgets::<gtk::Switch>(&self.row(title).expect("the row of the plugin"))
            .into_iter()
            .next()
            .unwrap()
    }

    /// The text under `title` in the row of the plugin `plugin`.
    fn detail(&self, plugin: &str, title: &str) -> Option<String> {
        widgets::<adw::ActionRow>(&self.row(plugin)?)
            .into_iter()
            .find(|row| row.title() == title)
            .map(|row| row.subtitle().unwrap_or_default().to_string())
    }

    #[track_caller]
    fn activate(&self, title: &str) {
        let row = widgets::<adw::ButtonRow>(&self.root)
            .into_iter()
            .find(|row| row.title() == title)
            .expect("the button");
        row.emit_by_name::<()>("activated", &[]);
        pump(Duration::from_millis(300));
    }

    /// Whether some label shows exactly `text`, as it is.
    fn shows(&self, text: &str) -> bool {
        widgets::<gtk::Label>(&self.root)
            .into_iter()
            .any(|label| label.text() == text)
    }
}

fn question(window: &LcmdWindow) -> Option<QuestionDialog> {
    let dialogs = window.dialogs();
    (0..dialogs.n_items())
        .filter_map(|index| dialogs.item(index).and_downcast::<QuestionDialog>())
        .find(|dialog| dialog.widget_name() == "plugin-trust-question")
}

pub(super) fn answer(window: &LcmdWindow, response: &str) {
    pump_until("the question", || question(window).is_some());
    question(window).unwrap().respond(response);
    pump(Duration::from_millis(400));
}

fn knows_boxes(window: &LcmdWindow) -> bool {
    window.registry().archives().is_plugin_name("a.box")
}

fn running() -> bool {
    crate::plugins::test_host().is_some_and(|host| host.status(ID).running)
}

fn inside_box(harness: &Harness) -> Location {
    Location::Archive {
        container: Box::new(Location::local(harness.directory.join("files/a.box"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }
}

/// Makes the active panel of `window` show the inside of the box.
fn enter_box(harness: &Harness, window: &LcmdWindow) {
    window.dispatch(Msg::Navigate(inside_box(harness)));
    pump_until("the archive", || {
        window.location(window.active()) == inside_box(harness) && !window.is_loading()
    });
    pump_until("the member", || {
        window.with_state(|state| {
            state
                .active_tab()
                .listing
                .entries
                .iter()
                .any(|entry| entry.name == "a.txt")
        })
    });
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_page_lists_plugins_with_their_texts_as_plain_text_and_starts_none() {
    install_boxes();
    install("broken", "id = ", &[]);
    install(
        "future",
        "id = \"future\"\nname = \"Future\"\nversion = \"9\"\nprotocol = 2\n",
        &[],
    );
    install(
        "windows-only",
        "id = \"windows-only\"\nname = \"Windows only\"\nversion = \"1\"\nprotocol = 1\n\
         [program.windows]\nfile = \"a.exe\"\n",
        &[],
    );
    install(
        "no-program",
        "id = \"no-program\"\nname = \"No program\"\nversion = \"1\"\nprotocol = 1\n\
         [program]\nfile = \"missing\"\n",
        &[],
    );
    install(
        "newer",
        "id = \"newer\"\nname = \"Newer\"\nversion = \"1\"\nprotocol = 1\n\
         [program]\ninterpreter = \"python3\"\nfile = \"a.py\"\n\
         [[provides]]\nkind = \"later\"\n",
        &[("a.py", "")],
    );
    let harness = Harness::new("plugins-list");
    let window = harness.window();
    assert!(
        crate::plugins::test_host().is_none(),
        "no host with no plugin on"
    );
    let page = PluginsPage::open(&window);
    let row = page.row(NAME).expect("the plugin by its name");
    assert_eq!(row.subtitle(), "Off");
    assert!(page.shows(NAME), "markup of a manifest is shown, not used");
    assert_eq!(page.detail(NAME, "Version").as_deref(), Some("1.0"));
    assert_eq!(page.detail(NAME, "Author").as_deref(), Some("Ann <ann>"));
    assert!(page.shows("Ann <ann>") && page.shows("Opens <i>boxes</i>."));
    let adds = page.detail(NAME, "Adds").unwrap();
    assert!(adds.contains("Archive type: Box (.box)"), "{adds}");
    assert!(adds.contains("Fields of files: Facts"), "{adds}");
    let newer = page.detail("Newer", "Adds").unwrap();
    assert!(newer.contains("later: not supported"), "{newer}");
    assert!(page.detail(NAME, "Folder").unwrap().ends_with(ID));
    assert!(page.switch(NAME).is_sensitive() && !page.switch(NAME).is_active());
    for (name, reason) in [
        ("broken", "cannot be used"),
        ("future", "protocol 2 is not supported"),
        // Its program is for Windows only, and is not there.
        (
            "Windows only",
            if cfg!(windows) {
                "cannot be used: a.exe"
            } else {
                "does not support this system"
            },
        ),
        ("No program", "cannot be used: missing"),
    ] {
        let row = page.row(name).unwrap_or_else(|| panic!("{name}"));
        let state = row.subtitle();
        assert!(state.contains(reason), "{name}: {state}");
        assert!(!page.switch(name).is_sensitive(), "{name}");
    }
    assert!(!running() && !knows_boxes(&window));
    (page.close)();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn turning_on_asks_once_and_turning_off_leaves_the_archive() {
    install_boxes();
    let harness = Harness::new("plugins-switch");
    let window = harness.window();
    let page = PluginsPage::open(&window);
    page.switch(NAME).set_active(true);
    let text = || question(&window).map(|dialog| dialog.body());
    pump_until("the question", || text().is_some());
    assert!(text().unwrap().contains("all your rights"));
    answer(&window, "cancel");
    assert!(!page.switch(NAME).is_active());
    assert!(harness.plugins().trusted.is_empty() && !knows_boxes(&window));

    page.switch(NAME).set_active(true);
    answer(&window, "on");
    assert!(harness.plugins().any_on());
    assert!(knows_boxes(&window));
    assert_eq!(page.row(NAME).unwrap().subtitle(), "On");
    assert!(!running(), "turning on starts nothing");
    let machine = std::fs::read_to_string(harness.directory.join("config/machine.toml")).unwrap();
    assert!(machine.contains(ID), "{machine}");
    (page.close)();
    pump(Duration::from_millis(400));

    enter_box(&harness, &window);
    assert!(running());

    let page = PluginsPage::open(&window);
    page.switch(NAME).set_active(false);
    pump(Duration::from_millis(500));
    assert!(!harness.plugins().any_on() && !knows_boxes(&window));
    assert_eq!(window.location(window.active()), harness.files());
    pump_until("the files", || !window.is_loading());
    // The path bar says where the panel is now.
    assert_eq!(
        window.path_entry().text(),
        harness.directory.join("files").to_str().unwrap()
    );
    window.with_state(|state| {
        let tab = state.active_tab();
        assert!(matches!(
            tab.load,
            lcmd_core::state::LoadState::Loaded { .. }
        ));
        assert_eq!(
            tab.cursor.as_ref().map(|key| key.name.clone()),
            Some("a.box".into())
        );
    });
    pump_until("the process gone", || !running());

    // Allowed before: no second question.
    page.switch(NAME).set_active(true);
    pump(Duration::from_millis(400));
    assert!(question(&window).is_none());
    assert!(harness.plugins().any_on() && knows_boxes(&window));
    (page.close)();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn forgetting_the_trust_stops_the_plugin_and_turning_it_on_asks_again() {
    install_boxes();
    let harness = Harness::new("plugins-forget");
    let window = harness.window();
    let page = PluginsPage::open(&window);
    page.row(NAME).unwrap().set_expanded(true);
    let forget = || {
        widgets::<adw::ButtonRow>(&page.row(NAME).unwrap())
            .into_iter()
            .find(|row| row.title() == "Forget trust")
            .unwrap()
    };
    assert!(!forget().is_visible(), "nothing to forget yet");
    page.switch(NAME).set_active(true);
    answer(&window, "on");
    assert!(forget().is_visible());
    // The focus scrolls the page to the row.
    forget().grab_focus();
    for (suffix, scheme) in [
        ("light", adw::ColorScheme::ForceLight),
        ("dark", adw::ColorScheme::ForceDark),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        screenshot(&window, &format!("plugins-forget-trust-{suffix}"));
    }
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    (page.close)();
    pump(Duration::from_millis(400));
    enter_box(&harness, &window);
    assert!(running());

    let page = PluginsPage::open(&window);
    page.row(NAME).unwrap().set_expanded(true);
    let forget = widgets::<adw::ButtonRow>(&page.row(NAME).unwrap())
        .into_iter()
        .find(|row| row.title() == "Forget trust")
        .unwrap();
    forget.grab_focus();
    forget.emit_by_name::<()>("activated", &[]);
    pump(Duration::from_millis(600));
    assert!(harness.plugins().trusted.is_empty() && !knows_boxes(&window));
    assert!(!forget.is_visible());
    assert!(!page.switch(NAME).is_active());
    assert!(page.switch(NAME).has_focus(), "the focus is not lost");
    assert_eq!(page.row(NAME).unwrap().subtitle(), "Off");
    pump_until("the process gone", || !running());

    page.switch(NAME).set_active(true);
    pump_until("the question again", || question(&window).is_some());
    answer(&window, "cancel");
    assert_eq!(harness.plugins(), PluginsConfig::default());
    (page.close)();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn turning_on_keeps_the_scroll_position_and_the_focus() {
    install_boxes();
    // Its commands add rows to the Keyboard page, above the Plugins page.
    install(
        "test.commands",
        include_str!("../../../../lcmd-plugin/tests/python/commands.toml"),
        &[
            (
                "test_commands.py",
                include_str!("../../../../lcmd-plugin/tests/python/test_commands.py"),
            ),
            (
                "lcmd_plugin.py",
                include_str!("../../../../../plugins/python/lcmd_plugin.py"),
            ),
        ],
    );
    for number in 0..15 {
        let id = format!("other-{number:02}");
        let text = format!(
            "id = \"{id}\"\nname = \"{id}\"\nversion = \"1\"\nprotocol = 1\n\
             [program]\ninterpreter = \"python3\"\nfile = \"a.py\"\n"
        );
        install(&id, &text, &[("a.py", "")]);
    }
    let harness = Harness::new("plugins-scroll");
    let window = harness.window();
    let page = PluginsPage::open(&window);
    let scrolled = page.root.downcast_ref::<gtk::ScrolledWindow>().unwrap();
    let adjustment = scrolled.vadjustment();
    let top = |name: &str| {
        let point = gtk::graphene::Point::new(0.0, 0.0);
        let row = page.row(name).unwrap();
        f64::from(row.compute_point(scrolled, &point).unwrap().y())
    };
    for name in ["other-07", "other-14", NAME, "Test commands"] {
        let switch = page.switch(name);
        let wanted = adjustment.value() + top(name) - f64::from(scrolled.height()) / 2.0;
        adjustment.set_value(wanted);
        switch.grab_focus();
        pump(Duration::from_millis(400));
        let (before, value) = (top(name), adjustment.value());
        for on in [true, false] {
            page.switch(name).set_active(on);
            if on {
                answer(&window, "on");
            }
            pump(Duration::from_millis(700));
            assert_eq!(page.switch(name).is_active(), on);
            // The page scrolls by itself only where rows were added above.
            assert!(
                (top(name) - before).abs() < 2.0,
                "{name} on={on}: the row went from {before} to {}, the page from {value} to {}",
                top(name),
                adjustment.value()
            );
            assert!(page.switch(name).has_focus(), "{name} on={on}: the focus");
        }
    }
    (page.close)();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn all_windows_follow_the_switch() {
    install_boxes();
    let harness = Harness::new("plugins-windows");
    let first = harness.window();
    let second = harness.window();
    let page = PluginsPage::open(&first);
    let other = PluginsPage::open(&second);
    page.switch(NAME).set_active(true);
    answer(&first, "on");
    assert!(knows_boxes(&first) && knows_boxes(&second));
    pump_until("the other page", || other.switch(NAME).is_active());
    (page.close)();
    (other.close)();
    pump(Duration::from_millis(400));
    enter_box(&harness, &first);
    enter_box(&harness, &second);
    // A tab in the background inside the archive leaves it, too.
    second.dispatch(Msg::OpenTabAt(harness.files()));
    pump_until("the new tab", || !second.is_loading());

    let page = PluginsPage::open(&second);
    page.switch(NAME).set_active(false);
    pump(Duration::from_millis(500));
    assert!(!knows_boxes(&first) && !knows_boxes(&second));
    assert_eq!(first.location(first.active()), harness.files());
    second.with_state(|state| {
        for panel in &state.panels {
            for tab in &panel.tabs {
                assert_eq!(tab.location, harness.files());
            }
        }
    });
    (page.close)();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_plugin_that_keeps_crashing_says_so_and_can_be_tried_again() {
    let folder = install_boxes();
    let harness = Harness::new("plugins-crash");
    {
        let mut plugins = PluginsConfig::default();
        let found = lcmd_core::plugins::find_plugins(&standard_folders());
        assert!(plugins.turn_on(&found[0]), "{folder:?}");
        let mut store = harness.store.borrow_mut();
        store
            .as_mut()
            .unwrap()
            .set("plugins.trusted", &plugins.trusted)
            .unwrap();
    }
    let window = harness.window();
    assert!(knows_boxes(&window), "on since the start");
    assert!(!running());
    let host = crate::plugins::test_host().unwrap();
    for _ in 0..5 {
        let crashed = host.call(
            ID,
            "test.crash",
            Default::default(),
            &CancelToken::default(),
        );
        assert!(crashed.is_err());
    }
    assert!(host.status(ID).gave_up);
    let page = PluginsPage::open(&window);
    let state = page.row(NAME).unwrap().subtitle();
    assert!(state.contains("failed several times"), "{state}");
    assert!(page.shows("about to crash"), "the last output");
    page.activate("Try again");
    assert!(!host.status(ID).gave_up);
    pump_until("the state", || page.row(NAME).unwrap().subtitle() == "On");
    (page.close)();
}

/// The panel asks for the listing and for what is said below it: a plugin that
/// does not answer is not started again for the second.
#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_plugin_that_does_not_answer_is_started_once() {
    let folder = install(
        ID,
        &format!(
            "id = \"{ID}\"\nname = \"{NAME}\"\nversion = \"1.0\"\nprotocol = 1\n\
             [program]\ninterpreter = \"python3\"\nfile = \"silent.py\"\n\
             [[provides]]\nkind = \"filesystem\"\nscheme = \"own\"\nlabel = \"Own\"\n\
             [[provides]]\nkind = \"archive\"\ntype = \"box\"\nlabel = \"Box\"\n\
             suffixes = [\".box\"]\n"
        ),
        &[(
            "silent.py",
            "import os, sys\n\
             log = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'starts.log')\n\
             with open(log, 'a') as starts:\n    starts.write('start\\n')\n\
             sys.stdin.buffer.read()\n",
        )],
    );
    let harness = Harness::new("plugins-silent");
    {
        let mut plugins = PluginsConfig::default();
        let found = lcmd_core::plugins::find_plugins(&standard_folders());
        assert!(plugins.turn_on(&found[0]), "{folder:?}");
        let mut store = harness.store.borrow_mut();
        store
            .as_mut()
            .unwrap()
            .set("plugins.trusted", &plugins.trusted)
            .unwrap();
    }
    let window = harness.window();
    let starts =
        || std::fs::read_to_string(folder.join("starts.log")).map_or(0, |log| log.lines().count());
    let failed = || {
        window.with_state(|state| {
            matches!(state.active_tab().load, lcmd_core::LoadState::Failed { .. })
        })
    };
    window.dispatch(Msg::Navigate(inside_box(&harness)));
    pump_until("the error", failed);
    // A second start comes after a pause of half a second.
    pump(Duration::from_secs(3));
    assert_eq!(starts(), 1, "for an archive");
    window.dispatch(Msg::Refresh);
    pump_until("the second error", || starts() == 2 && failed());
    pump(Duration::from_secs(3));
    assert_eq!(starts(), 2, "once more, as the user asked for it");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_folder_opens_in_the_panel_and_new_plugins_are_found() {
    let harness = Harness::new("plugins-folder");
    let window = harness.window();
    let folder = plugins_folder();
    let _ = std::fs::remove_dir_all(&folder);
    let page = PluginsPage::open(&window);
    assert!(page.row(NAME).is_none());
    assert!(
        widgets::<adw::ActionRow>(&page.root)
            .iter()
            .any(|row| row.title() == "No plugins found")
    );
    install_boxes();
    page.activate("Look for plugins again");
    pump_until("the new plugin", || page.row(NAME).is_some());
    std::fs::remove_dir_all(&folder).unwrap();
    page.activate("Open plugin folder");
    assert!(folder.is_dir(), "made when missing");
    pump_until("the folder in the panel", || {
        window.location(window.active()) == Location::local(&folder)
    });
    assert!(!running());
}

/// Whether the process `pid` runs.
#[cfg(windows)]
fn runs(pid: u64) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/NH", "/FO", "CSV", "/FI", &format!("PID eq {pid}")])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

/// Whether the process `pid` runs.
#[cfg(not(windows))]
fn runs(pid: u64) -> bool {
    std::fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("stat")).is_ok_and(
        |stat| {
            stat.rsplit_once(") ")
                .is_some_and(|(_, rest)| !rest.starts_with(['Z', 'X']))
        },
    )
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn quitting_ends_the_plugins() {
    use crate::window::gui_tests::quit_tests::{act, folders, start};

    install_boxes();
    let root = folders("plugins-quit");
    {
        let mut plugins = PluginsConfig::default();
        assert!(plugins.turn_on(&lcmd_core::plugins::find_plugins(&standard_folders())[0]));
        let mut store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        store.set("plugins.trusted", &plugins.trusted).unwrap();
        store.save().unwrap();
    }
    let pid = Rc::new(std::cell::Cell::new(0));
    let found = pid.clone();
    start(&root, move |windows| {
        let host = crate::plugins::test_host().expect("on since the start");
        let answer = host
            .call(ID, "test.pid", Default::default(), &CancelToken::default())
            .unwrap();
        found.set(answer.as_u64().unwrap());
        assert!(runs(found.get()));
        act(&windows[0], "quit");
        true
    });
    assert!(pid.get() > 0 && !runs(pid.get()), "the plugin is gone");
}

/// Saves a screenshot of the window into `LCMD_SHOT_DIR` (nothing when unset).
fn screenshot(window: &LcmdWindow, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    pump(Duration::from_millis(700));
    crate::devtools::window_texture(window)
        .expect("window texture")
        .save_to_png(Path::new(&dir).join(format!("{name}.png")))
        .expect("PNG");
}

/// Scrolls Preferences to its end, where the plugins are.
fn to_the_end(page: &PluginsPage) {
    let scrolled = page.root.downcast_ref::<gtk::ScrolledWindow>().unwrap();
    pump(Duration::from_millis(500));
    let adjustment = scrolled.vadjustment();
    adjustment.set_value(adjustment.upper());
}

/// The page with a plugin that is on, one that cannot be used and one that
/// failed, and the question, in a wide and in a phone-sized window.
#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_page_fits_a_narrow_window_in_light_and_dark() {
    install_boxes();
    install("broken", "id = ", &[]);
    let harness = Harness::new("plugins-pictures");
    let window = harness.window();
    let page = PluginsPage::open(&window);
    page.row(NAME).unwrap().set_expanded(true);
    for (suffix, scheme) in [
        ("light", adw::ColorScheme::ForceLight),
        ("dark", adw::ColorScheme::ForceDark),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        to_the_end(&page);
        screenshot(&window, &format!("plugins-{suffix}"));
    }
    page.switch(NAME).set_active(true);
    pump_until("the question", || question(&window).is_some());
    screenshot(&window, "plugins-question-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
    screenshot(&window, "plugins-question-light");
    answer(&window, "on");
    let host = crate::plugins::test_host().unwrap();
    for _ in 0..5 {
        assert!(
            host.call(
                ID,
                "test.crash",
                Default::default(),
                &CancelToken::default()
            )
            .is_err()
        );
    }
    crate::plugins::rescan(&harness.plugins());
    pump(Duration::from_millis(400));
    to_the_end(&page);
    screenshot(&window, "plugins-crashed-light");
    (page.close)();
    pump(Duration::from_millis(400));

    crate::tests::test_input::resize_shown_window(&window, 360, 720);
    pump_until("a narrow window", || window.width() <= 360);
    let page = PluginsPage::open(&window);
    page.row(NAME).unwrap().set_expanded(true);
    // Narrow Preferences start at the list of sections.
    let split = std::iter::successors(Some(page.root.clone()), gtk::Widget::parent)
        .find_map(|widget| widget.downcast::<adw::NavigationSplitView>().ok())
        .expect("the split view");
    split.set_show_content(true);
    pump(Duration::from_millis(600));
    // Rows of other sections (the bookmark editor) are wider than such a
    // window; without them the picture shows this page alone.
    let sections: Vec<gtk::Widget> = widgets::<gtk::Widget>(&page.root)
        .into_iter()
        .filter(|widget| widget.has_css_class("preferences-section"))
        .collect();
    for section in &sections[..sections.len() - 1] {
        section.set_visible(false);
    }
    pump(Duration::from_millis(600));
    assert!(window.width() <= 360, "nothing forces the window wider");
    for (row, what) in [(page.row(NAME), "plugin"), (page.row("broken"), "broken")] {
        let row = row.unwrap();
        let bounds = row.compute_bounds(&window).unwrap();
        assert!(
            bounds.x() >= 0.0 && bounds.x() + bounds.width() <= 360.0,
            "{what} {bounds:?}"
        );
    }
    screenshot(&window, "plugins-narrow-light");
    to_the_end(&page);
    screenshot(&window, "plugins-narrow-end-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot(&window, "plugins-narrow-end-dark");
    (page.close)();
}

/// Names, roles, labels and Tab reach of the plugins and of the question
/// (`a11y_` in the name: run with GTK's test accessibility backend).
#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a11y_audit_plugins_page() {
    use crate::a11y::a11y_audit;

    assert!(a11y_audit::backend_available());
    install_boxes();
    install("broken", "id = ", &[]);
    let harness = Harness::new("plugins-a11y");
    let window = harness.window();
    let page = PluginsPage::open(&window);
    page.row(NAME).unwrap().set_expanded(true);
    to_the_end(&page);
    pump(Duration::from_millis(600));
    let section = widgets::<gtk::Widget>(&page.root)
        .into_iter()
        .rfind(|widget| widget.has_css_class("preferences-section"))
        .unwrap();
    let audit = || {
        let mut findings = a11y_audit::audit_tree(&section);
        findings.extend(a11y_audit::audit_keyboard_access(&section));
        findings
    };
    assert_eq!(audit(), Vec::<String>::new());
    page.switch(NAME).set_active(true);
    pump_until("the question", || question(&window).is_some());
    let dialog: adw::Dialog = question(&window).unwrap().upcast();
    pump(Duration::from_millis(600));
    let mut findings = a11y_audit::audit_question_dialog(&dialog);
    findings.extend(a11y_audit::audit_tree(dialog.upcast_ref()));
    assert_eq!(findings, Vec::<String>::new());
    answer(&window, "on");
    let host = crate::plugins::test_host().unwrap();
    for _ in 0..5 {
        assert!(
            host.call(
                ID,
                "test.crash",
                Default::default(),
                &CancelToken::default()
            )
            .is_err()
        );
    }
    crate::plugins::rescan(&harness.plugins());
    pump(Duration::from_millis(600));
    assert!(page.shows("about to crash"));
    // The switch keeps the focus when the rows are made again.
    page.switch(NAME).grab_focus();
    crate::plugins::rescan(&harness.plugins());
    pump(Duration::from_millis(400));
    assert!(page.switch(NAME).has_focus() && page.row(NAME).unwrap().is_expanded());
    assert_eq!(audit(), Vec::<String>::new());
    (page.close)();
}

#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_page_of_a_failed_plugin_shows_its_last_error_line() {
    install(
        "test.crash",
        "id = \"test.crash\"\nname = \"Crash\"\nversion = \"1.0\"\nprotocol = 1\n\
         [program]\ninterpreter = \"python3\"\nfile = \"crash.py\"\n\
         [[provides]]\nkind = \"archive\"\ntype = \"crash\"\nlabel = \"Crash\"\n\
         suffixes = [\".crash\"]\n",
        &[(
            "crash.py",
            "import sys\nsys.stderr.write('first\\nboom \\x1b[31mred\\x1b[0m <b>\\n\\n')\n\
             sys.exit(2)\n",
        )],
    );
    let harness = Harness::new("pluginerror");
    let file = harness.directory.join("files/a.crash");
    std::fs::write(&file, "x").unwrap();
    {
        let mut plugins = PluginsConfig::default();
        let found = lcmd_core::plugins::find_plugins(&standard_folders());
        assert!(plugins.turn_on(&found[0]));
        let mut store = harness.store.borrow_mut();
        store
            .as_mut()
            .unwrap()
            .set("plugins.trusted", &plugins.trusted)
            .unwrap();
    }
    let window = harness.window();
    window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(file)),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    pump_until("the error page", || {
        window.panel(window.active()).error_page_state().is_some()
    });
    let (_, description, _) = window.panel(window.active()).error_page_state().unwrap();
    let line = description.lines().last().unwrap();
    assert!(line.contains("boom"), "{description}");
    assert!(line.contains("&lt;b&gt;"), "{description}");
    assert!(!description.contains('\u{1b}'), "{description:?}");
    assert!(!description.contains("first"), "{description}");
    window.close();
}

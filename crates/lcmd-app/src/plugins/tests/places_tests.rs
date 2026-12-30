//! GUI tests of the places of plugins: the form of a saved one, connecting with
//! the questions of the plugin, and what else the app does with such a place.
//! They use the Python test plugin of `crates/lcmd-plugin`, whose places are
//! local folders. Ignored: each GUI test runs in its own process.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use lcmd_core::network::{CredentialMode, NetworkLocation};
use lcmd_core::plugins::{Origin, standard_folders};
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, PluginsConfig, Side};
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::network::net_locations::{self, EditForm};
use crate::window::{LcmdWindow, WindowOptions};

const ID: &str = "test.python";
const PASSWORD: &str = "zażółć-s3cret";

const MANIFEST: &str = r#"id = "test.python"
name = "Boxes"
version = "1.0"
protocol = 1
[program]
interpreter = "python3"
file = "test_plugin.py"

[[provides]]
kind = "filesystem"
scheme = "files"
label = "Test files"
can = ["write", "create_folder", "remove", "remove_folder", "rename", "ranges", "space"]
[[provides.fields]]
key = "root"
type = "text"
label = "Root folder"
required = true
[[provides.fields]]
key = "login"
type = "text"
label = "Login"
[[provides.fields]]
key = "logins"
type = "text"
label = "Logins"
[[provides.fields]]
key = "fault"
type = "text"
label = "Fault"
[[provides.fields]]
key = "log"
type = "text"
label = "Log"
[[provides.fields]]
key = "certificate"
type = "text"
label = "Certificate"
[[provides.fields]]
key = "port"
type = "number"
label = "Port"
default = 22
min = 1
max = 65535
[[provides.fields]]
key = "security"
type = "choice"
label = "Security"
default = "tls"
choices = [ { value = "tls", label = "TLS" }, { value = "none", label = "<b>None</b>" } ]
[[provides.fields]]
key = "hidden"
type = "bool"
label = "Show hidden"
[[provides.fields]]
key = "password"
type = "secret"
label = "Password"

[[provides]]
kind = "filesystem"
scheme = "own"
label = "Own"

[[provides]]
kind = "filesystem"
scheme = "kept"
label = "Kept things"
can = ["write", "atomic_write", "remove"]
remove_note = "Items are only marked <here>; the server removes them."
[[provides.fields]]
key = "root"
type = "text"
label = "Root folder"
required = true

[[provides]]
kind = "metadata"
id = "facts"
name = "Facts"
suffixes = [".facts"]
[[provides.fields]]
id = "text"
label = "Text"
type = "text"

[[provides]]
kind = "archive"
type = "box"
label = "Box"
suffixes = [".box"]
"#;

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

#[track_caller]
fn pump_until(what: &str, predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !predicate() && Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn install() {
    let folder = standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path
        .join(ID);
    assert!(
        std::env::var_os("XDG_DATA_HOME").is_some(),
        "GUI tests run with their own data folder (tools/test-in-container.sh)"
    );
    std::fs::create_dir_all(folder.join("own")).unwrap();
    for (name, text) in [
        ("plugin.toml", MANIFEST),
        (
            "test_plugin.py",
            include_str!("../../../../lcmd-plugin/tests/python/test_plugin.py"),
        ),
        (
            "lcmd_plugin.py",
            include_str!("../../../../../plugins/python/lcmd_plugin.py"),
        ),
        ("own/from the plugin.txt", "x"),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
}

struct Harness {
    app: adw::Application,
    store: Rc<RefCell<Option<ConfigStore>>>,
    directory: PathBuf,
}

impl Harness {
    /// With the plugin installed and, if `on`, turned on.
    fn new(name: &str, on: bool) -> Self {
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
        for folder in ["config", "files", "place/sub"] {
            std::fs::create_dir_all(directory.join(folder)).unwrap();
        }
        std::fs::write(directory.join("files/local.txt"), "local").unwrap();
        std::fs::write(directory.join("place/hello.txt"), "hello").unwrap();
        std::fs::write(directory.join("place/sub/inner.txt"), "inner").unwrap();
        std::fs::write(directory.join("password"), PASSWORD).unwrap();
        crate::network::credentials::disable_keyring();
        crate::network::credentials::set_config_dir(Some(directory.join("config")));
        install();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        if on {
            let mut plugins = PluginsConfig::default();
            plugins.turn_on(&lcmd_core::plugins::find_plugins(&standard_folders())[0]);
            store.set("plugins.trusted", &plugins.trusted).unwrap();
            store.save().unwrap();
        }
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            directory,
        }
    }

    fn files(&self) -> Location {
        Location::local(self.directory.join("files"))
    }

    /// Saves a place named `name` with these settings besides its root.
    fn save(&self, name: &str, more: &[(&str, &str)]) -> NetworkLocation {
        let mut location = NetworkLocation::new(name, "lcmd-plugin://files.test.python/").unwrap();
        let root = self.directory.join("place").display().to_string();
        location
            .settings
            .insert("root".into(), toml::Value::String(root));
        for (key, value) in more {
            location
                .settings
                .insert((*key).into(), toml::Value::String((*value).into()));
        }
        let mut store = self.store.borrow_mut();
        let store = store.as_mut().unwrap();
        let mut locations = store.config().network.locations.clone();
        locations.push(location.clone());
        store.set("network.locations", &locations).unwrap();
        store.save().unwrap();
        location
    }

    /// A `@file` setting of the test plugin.
    fn at(&self, file: &str) -> String {
        format!("@{}", self.directory.join(file).display())
    }

    fn saved(&self) -> Vec<NetworkLocation> {
        let store = self.store.borrow();
        store.as_ref().unwrap().config().network.locations.clone()
    }

    fn window_showing(&self, left: Location) -> LcmdWindow {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let window = LcmdWindow::new(
            &self.app,
            AppState::new(left, self.files()),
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

    fn window(&self) -> LcmdWindow {
        self.window_showing(self.files())
    }

    /// No file of the configuration holds the password as it is.
    #[track_caller]
    fn assert_password_not_written(&self) {
        fn check(folder: &Path) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    assert!(
                        !bytes
                            .windows(PASSWORD.len())
                            .any(|window| window == PASSWORD.as_bytes()),
                        "the password is in {}",
                        path.display()
                    );
                }
            }
        }
        check(&self.directory.join("config"));
    }
}

fn place(path: &str, location: &NetworkLocation) -> Location {
    let uri = location.mount_uri();
    Location::Remote {
        uri: format!("{uri}{path}"),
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

fn widgets<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut all = Vec::new();
    collect(root.upcast_ref(), &mut all);
    all.into_iter()
        .filter_map(|widget| widget.downcast().ok())
        .collect()
}

fn shows(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    widgets::<gtk::Label>(root)
        .iter()
        .any(|label| label.text().contains(text))
}

fn dialog(window: &LcmdWindow, name: &str) -> Option<QuestionDialog> {
    let dialogs = window.dialogs();
    (0..dialogs.n_items())
        .filter_map(|index| dialogs.item(index).and_downcast::<QuestionDialog>())
        .find(|dialog| dialog.widget_name() == name)
}

#[track_caller]
fn wait_dialog(window: &LcmdWindow, name: &str) -> QuestionDialog {
    pump_until(name, || dialog(window, name).is_some());
    pump(Duration::from_millis(200));
    dialog(window, name).unwrap()
}

fn respond(dialog: &QuestionDialog, response: &str) {
    dialog.respond(response);
    pump(Duration::from_millis(400));
}

/// Keeps the password that, without a keyring, went to the settings file:
/// that is said once, not once for each of the location's passwords. Where the
/// system has no keyring it is what the user expects, and nothing is said.
#[track_caller]
fn keep_in_settings(window: &LcmdWindow) {
    if !lcmd_gio::keyring::possible() {
        assert!(dialog(window, "password-in-settings").is_none());
        return;
    }
    respond(&wait_dialog(window, "password-in-settings"), "keep");
    assert!(dialog(window, "password-in-settings").is_none());
}

/// Types `password` in the question of the plugin and answers it.
fn log_in(dialog: &QuestionDialog, password: &str, remember: bool) {
    let content = dialog.extra_child().unwrap();
    widgets::<gtk::PasswordEntry>(&content)[0].set_text(password);
    widgets::<gtk::CheckButton>(&content)[0].set_active(remember);
    respond(dialog, "log-in");
}

fn names(window: &LcmdWindow, side: Side) -> Vec<String> {
    window.with_active_tab(side, |tab| {
        tab.listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    })
}

#[track_caller]
fn wait_listed(window: &LcmdWindow, side: Side, location: &Location, name: &str) {
    let listed = || {
        window.location(side) == *location
            && !window.is_loading()
            && names(window, side).iter().any(|entry| entry == name)
    };
    let deadline = Instant::now() + PATIENCE;
    while !listed() && Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(
        listed(),
        "no {name}: at {}, {:?}, {:?}, dialogs {}",
        window.location(side),
        names(window, side),
        failure(window, side),
        window.dialogs().n_items(),
    );
}

fn failure(window: &LcmdWindow, side: Side) -> Option<String> {
    window.with_active_tab(side, |tab| match &tab.load {
        LoadState::Failed { message, .. } => Some(message.clone()),
        _ => None,
    })
}

/// How many processes of the plugin have been started.
fn running() -> bool {
    crate::plugins::test_host().is_some_and(|host| host.status(ID).running)
}

fn stop_plugin() {
    crate::plugins::test_host().unwrap().stop(ID);
    pump_until("the plugin stopped", || !running());
}

fn screenshot(window: &LcmdWindow, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    let style = adw::StyleManager::default();
    for (scheme, suffix) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        style.set_color_scheme(scheme);
        pump(Duration::from_millis(700));
        crate::devtools::window_texture(window)
            .expect("window texture")
            .save_to_png(Path::new(&dir).join(format!("{name}-{suffix}.png")))
            .expect("PNG");
    }
    style.set_color_scheme(adw::ColorScheme::Default);
}

fn row_titled<T: IsA<adw::PreferencesRow> + IsA<gtk::Widget>>(form: &EditForm, title: &str) -> T {
    widgets::<T>(&form.dialog)
        .into_iter()
        .find(|row| row.title() == title && row.is_visible())
        .unwrap_or_else(|| panic!("no row {title}"))
}

/// Opens the form of a new location with the first protocol whose name holds `kind`.
fn add_form(window: &LcmdWindow, kind: &str) -> Rc<EditForm> {
    net_locations::open(window);
    pump(Duration::from_millis(300));
    let manager = net_locations::current().unwrap();
    EditForm::open(&manager, None);
    pump(Duration::from_millis(300));
    let form = manager.form.borrow().clone().unwrap();
    let model = form
        .protocol
        .model()
        .and_downcast::<gtk::StringList>()
        .unwrap();
    let index = (0..model.n_items())
        .find(|index| model.string(*index).is_some_and(|text| text.contains(kind)))
        .unwrap_or_else(|| {
            panic!(
                "no protocol {kind} in {:?}",
                (0..model.n_items())
                    .filter_map(|i| model.string(i))
                    .collect::<Vec<_>>()
            )
        });
    form.protocol.set_selected(index);
    pump(Duration::from_millis(300));
    form
}

fn set(form: &EditForm, title: &str, text: &str) {
    row_titled::<adw::EntryRow>(form, title).set_text(text);
}

fn submit(form: &Rc<EditForm>) {
    form.submit();
    pump(Duration::from_millis(500));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_place_is_added_checked_edited_duplicated_and_removed() {
    let harness = Harness::new("places-form", true);
    let window = harness.window();
    let form = add_form(&window, "Test files (Boxes)");
    assert!(!running(), "a form starts no plugin");
    assert!(!form.host.is_visible() && !form.username.is_visible());
    let plugin = form.plugin_form().unwrap();
    assert!(plugin.has_secret());
    let choice = row_titled::<adw::ComboRow>(&form, "Security");
    let choices = choice.model().and_downcast::<gtk::StringList>().unwrap();
    assert_eq!(
        choices.string(1).as_deref(),
        Some("<b>None</b>"),
        "as written"
    );
    assert_eq!(row_titled::<adw::EntryRow>(&form, "Port").text(), "22");

    submit(&form);
    assert_eq!(form.error.text(), "Enter “Root folder”.");
    set(
        &form,
        "Root folder",
        &harness.directory.join("place").display().to_string(),
    );
    set(&form, "Port", "70000");
    submit(&form);
    assert_eq!(
        form.error.text(),
        "“Port” must be a whole number from 1 to 65535."
    );
    set(&form, "Port", "2222");
    form.name.set_text("Work");
    choice.set_selected(1);
    row_titled::<adw::SwitchRow>(&form, "Show hidden").set_active(true);
    let plugin = form.plugin_form().unwrap();
    plugin.mode.set_selected(1);
    plugin.password.set_text(PASSWORD);
    screenshot(&window, "places-form");
    submit(&form);
    pump_until("saved", || harness.saved().len() == 1);
    let saved = harness.saved().remove(0);
    assert_eq!(saved.name, "Work");
    assert_eq!(saved.credential, CredentialMode::Stored);
    assert_eq!(saved.settings["port"].as_integer(), Some(2222));
    assert_eq!(saved.settings["security"].as_str(), Some("none"));
    assert_eq!(saved.settings["hidden"].as_bool(), Some(true));
    assert!(!saved.settings.contains_key("password"));
    pump(Duration::from_millis(500));
    harness.assert_password_not_written();

    let manager = net_locations::current().unwrap();
    assert!(shows(&manager.list, "Test files (Boxes)"));
    EditForm::open(&manager, Some(saved.clone()));
    pump(Duration::from_millis(300));
    let form = manager.form.borrow().clone().unwrap();
    assert!(!form.protocol.is_sensitive(), "what a place is stays");
    assert_eq!(row_titled::<adw::EntryRow>(&form, "Port").text(), "2222");
    assert_eq!(row_titled::<adw::ComboRow>(&form, "Security").selected(), 1);
    set(&form, "Port", "23");
    submit(&form);
    assert_eq!(harness.saved()[0].settings["port"].as_integer(), Some(23));

    let duplicate = widgets::<gtk::Button>(&manager.dialog)
        .into_iter()
        .find(|button| button.tooltip_text().as_deref() == Some("Duplicate location"))
        .unwrap();
    duplicate.emit_clicked();
    pump(Duration::from_millis(300));
    let locations = harness.saved();
    assert_eq!(locations.len(), 2);
    assert_ne!(locations[0].mount_uri(), locations[1].mount_uri());
    assert_eq!(locations[0].settings, locations[1].settings);
    let second = locations[1].id.clone();
    manager.delete_location(&second);
    pump(Duration::from_millis(300));
    assert_eq!(harness.saved().len(), 1);
    assert!(!running());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_password_is_asked_again_when_wrong_and_kept_when_told() {
    let harness = Harness::new("places-password", true);
    let login = harness.at("password");
    let location = harness.save("Work", &[("login", &login)]);
    let window = harness.window();
    let root = place("", &location);

    // Declined: the panel stays where it was, and nothing else is shown.
    crate::network::connect_location(&window, Side::Left, &location);
    let question = wait_dialog(&window, "plugin-password-question");
    assert!(question.body().contains("Boxes") && question.body().contains("Work"));
    respond(&question, "cancel");
    pump(Duration::from_millis(500));
    assert_eq!(window.location(Side::Left), harness.files());
    assert_eq!(window.dialogs().n_items(), 0);

    crate::network::connect_location(&window, Side::Left, &location);
    let question = wait_dialog(&window, "plugin-password-question");
    screenshot(&window, "places-password");
    log_in(&question, "not this", true);
    pump_until("asked again", || {
        dialog(&window, "plugin-password-question")
            .is_some_and(|d| shows(&d, "The server did not accept the password."))
    });
    let question = wait_dialog(&window, "plugin-password-question");
    log_in(&question, PASSWORD, true);
    wait_listed(&window, Side::Left, &root, "hello.txt");
    pump_until("remembered", || {
        harness.saved()[0].credential == CredentialMode::Stored
    });
    pump(Duration::from_millis(500));
    keep_in_settings(&window);
    harness.assert_password_not_written();
    assert_eq!(window.path_entry().text(), "Work:/");
    screenshot(&window, "places-panel");

    // A new process of the plugin gets the saved password without a question.
    window.dispatch(Msg::Navigate(harness.files()));
    pump(Duration::from_millis(300));
    stop_plugin();
    crate::plugins::places::forget(&location);
    window.dispatch(Msg::Navigate(root.clone()));
    wait_listed(&window, Side::Left, &root, "hello.txt");
    assert_eq!(window.dialogs().n_items(), 0);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
#[allow(clippy::too_many_lines)]
fn passwords_with_a_key_are_kept_one_by_one_and_removed_together() {
    let harness = Harness::new("places-keys", true);
    std::fs::write(
        harness.directory.join("logins"),
        format!("one={PASSWORD};two={PASSWORD}2"),
    )
    .unwrap();
    let logins = harness.at("logins");
    let location = harness.save("Work", &[("logins", &logins)]);
    let window = harness.window();
    let root = place("", &location);
    let restart = |location: &NetworkLocation| {
        window.dispatch(Msg::Navigate(harness.files()));
        pump(Duration::from_millis(300));
        stop_plugin();
        crate::plugins::places::forget(location);
        crate::network::connect_location(&window, Side::Left, location);
    };

    // The switch counts for its own question only.
    crate::network::connect_location(&window, Side::Left, &location);
    log_in(
        &wait_dialog(&window, "plugin-password-question"),
        PASSWORD,
        true,
    );
    let second = format!("{PASSWORD}2");
    log_in(
        &wait_dialog(&window, "plugin-password-question"),
        &second,
        false,
    );
    wait_listed(&window, Side::Left, &root, "hello.txt");
    pump_until("remembered", || harness.saved()[0].has_saved_password());
    assert_eq!(harness.saved()[0].credential, CredentialMode::Stored);
    pump(Duration::from_millis(500));
    keep_in_settings(&window);
    harness.assert_password_not_written();

    // Only the second one is asked for; now it is kept as well.
    restart(&location);
    log_in(
        &wait_dialog(&window, "plugin-password-question"),
        &second,
        true,
    );
    wait_listed(&window, Side::Left, &root, "hello.txt");
    keep_in_settings(&window);
    assert_eq!(window.dialogs().n_items(), 0);
    pump(Duration::from_millis(500));
    restart(&location);
    wait_listed(&window, Side::Left, &root, "hello.txt");
    assert_eq!(window.dialogs().n_items(), 0);

    // A refused one is asked for, and the other one stays.
    std::fs::write(
        harness.directory.join("logins"),
        format!("one=new;two={second}"),
    )
    .unwrap();
    restart(&location);
    let question = wait_dialog(&window, "plugin-password-question");
    assert!(shows(&question, "The server did not accept the password."));
    log_in(&question, "new", true);
    wait_listed(&window, Side::Left, &root, "hello.txt");
    keep_in_settings(&window);
    assert_eq!(window.dialogs().n_items(), 0);
    pump(Duration::from_millis(500));
    restart(&location);
    wait_listed(&window, Side::Left, &root, "hello.txt");
    assert_eq!(window.dialogs().n_items(), 0);

    // "Ask for password" in the form removes every one of them.
    let edit = || {
        net_locations::open(&window);
        pump(Duration::from_millis(300));
        let manager = net_locations::current().unwrap();
        EditForm::open(&manager, Some(harness.saved().remove(0)));
        pump(Duration::from_millis(300));
        let form = manager.form.borrow().clone().unwrap();
        (manager, form)
    };
    let (manager, form) = edit();
    form.plugin_form().unwrap().mode.set_selected(0);
    submit(&form);
    pump_until("removed", || !harness.saved()[0].has_saved_password());
    manager.dialog.close();
    pump(Duration::from_millis(500));
    restart(&location);
    for password in ["new", &second] {
        log_in(
            &wait_dialog(&window, "plugin-password-question"),
            password,
            true,
        );
    }
    wait_listed(&window, Side::Left, &root, "hello.txt");
    pump_until("remembered again", || {
        harness.saved()[0].has_saved_password()
    });
    pump(Duration::from_millis(500));
    keep_in_settings(&window);

    // Another name changes nothing, other settings are another server.
    let (manager, form) = edit();
    form.name.set_text("Works");
    submit(&form);
    pump(Duration::from_millis(500));
    assert!(harness.saved()[0].has_saved_password());
    EditForm::open(&manager, Some(harness.saved().remove(0)));
    pump(Duration::from_millis(300));
    let form = manager.form.borrow().clone().unwrap();
    set(&form, "Port", "23");
    submit(&form);
    pump_until("removed", || !harness.saved()[0].has_saved_password());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn answers_of_a_login_that_was_given_up_are_kept_after_all() {
    let harness = Harness::new("places-given-up", true);
    let login = harness.at("password");
    let location = harness.save("Work", &[("login", &login), ("certificate", "ab:cd")]);
    let window = harness.window();
    crate::network::connect_location(&window, Side::Left, &location);
    log_in(
        &wait_dialog(&window, "plugin-password-question"),
        PASSWORD,
        true,
    );
    respond(&wait_dialog(&window, "plugin-choice-question"), "cancel");
    assert!(!harness.saved()[0].has_saved_password(), "not used yet");

    // The password is known, so nobody asks for it again.
    crate::network::connect_location(&window, Side::Left, &location);
    respond(&wait_dialog(&window, "plugin-choice-question"), "choice-1");
    wait_listed(&window, Side::Left, &place("", &location), "hello.txt");
    pump_until("remembered", || harness.saved()[0].has_saved_password());
    assert!(!harness.saved()[0].answers.is_empty());
    harness.assert_password_not_written();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_saved_place_may_be_called_like_the_file_system() {
    let harness = Harness::new("places-names", true);
    let location = NetworkLocation::new("Own", "lcmd-plugin://own.test.python/").unwrap();
    {
        let mut store = harness.store.borrow_mut();
        let store = store.as_mut().unwrap();
        store
            .set("network.locations", std::slice::from_ref(&location))
            .unwrap();
        store.save().unwrap();
    }
    let window = harness.window();
    let saved = place("", &location);
    window.dispatch(Msg::Navigate(saved.clone()));
    wait_listed(&window, Side::Left, &saved, "from the plugin.txt");
    assert_eq!(window.path_entry().text(), "Own:/");
    assert_eq!(crate::plugins::places::parse("Own:/"), Some(saved));
    // It is the same place without the saved location.
    let own = "lcmd-plugin://own.test.python/";
    assert_eq!(crate::plugins::places::shown(own).as_deref(), Some("Own:/"));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_restored_place_asks_only_when_retried_and_a_choice_is_remembered() {
    let harness = Harness::new("places-restored", true);
    let login = harness.at("password");
    let location = harness.save("Work", &[("login", &login), ("certificate", "ab:cd")]);
    let root = place("", &location);
    let window = harness.window_showing(root.clone());
    pump_until("the failure", || failure(&window, Side::Left).is_some());
    assert_eq!(window.dialogs().n_items(), 0, "no question at the start");
    let panel = window.panel(Side::Left);
    let page = panel.upcast_ref::<gtk::Widget>();
    assert!(shows(page, "Work:/"));
    assert!(!shows(page, "lcmd-plugin://"), "the name, not the id");
    assert!(!failure(&window, Side::Left).unwrap().contains(PASSWORD));

    window.panel(Side::Left).retry_button().emit_clicked();
    let question = wait_dialog(&window, "plugin-password-question");
    log_in(&question, PASSWORD, false);
    let question = wait_dialog(&window, "plugin-choice-question");
    assert_eq!(question.default_response().as_deref(), Some("cancel"));
    screenshot(&window, "places-choice");
    respond(&question, "choice-1");
    wait_listed(&window, Side::Left, &root, "hello.txt");
    pump_until("remembered", || !harness.saved()[0].answers.is_empty());
    assert_eq!(harness.saved()[0].credential, CredentialMode::Ask);

    window.dispatch(Msg::Navigate(harness.files()));
    pump(Duration::from_millis(300));
    stop_plugin();
    crate::plugins::places::forget(&location);
    crate::network::connect_location(&window, Side::Left, &location);
    // Only the password: the answer is saved.
    let question = wait_dialog(&window, "plugin-password-question");
    log_in(&question, PASSWORD, false);
    wait_listed(&window, Side::Left, &root, "hello.txt");
    assert_eq!(window.dialogs().n_items(), 0);
    harness.assert_password_not_written();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_remembered_answer_is_forgotten_in_the_form_and_asked_again() {
    let harness = Harness::new("places-forget", true);
    let login = harness.at("password");
    let location = harness.save("Work", &[("login", &login), ("certificate", "ab:cd")]);
    let root = place("", &location);
    let window = harness.window();
    crate::network::connect_location(&window, Side::Left, &location);
    log_in(
        &wait_dialog(&window, "plugin-password-question"),
        PASSWORD,
        false,
    );
    respond(&wait_dialog(&window, "plugin-choice-question"), "choice-1");
    wait_listed(&window, Side::Left, &root, "hello.txt");
    pump_until("remembered", || !harness.saved()[0].answers.is_empty());
    window.dispatch(Msg::Navigate(harness.files()));
    pump(Duration::from_millis(300));

    let edit = || {
        net_locations::open(&window);
        pump(Duration::from_millis(300));
        let manager = net_locations::current().unwrap();
        EditForm::open(&manager, Some(harness.saved()[0].clone()));
        pump(Duration::from_millis(500));
        let form = manager.form.borrow().clone().unwrap();
        (manager, form)
    };
    let (manager, form) = edit();
    assert!(form.answers.is_visible());
    // The focus scrolls the form to the row.
    form.forget_answers.grab_focus();
    pump(Duration::from_millis(500));
    screenshot(&window, "places-remembered-answers");
    if std::env::var_os("LCMD_SHOT_DIR").is_some() {
        crate::tests::test_input::resize_shown_window(&window, 360, 720);
        pump_until("a narrow window", || window.width() <= 360);
        if let Some(scrolled) = form
            .forget_answers
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        {
            let adjustment = scrolled.vadjustment();
            adjustment.set_value(adjustment.upper());
        }
        pump(Duration::from_millis(500));
        screenshot(&window, "places-narrow-remembered-answers");
        assert!(window.width() <= 360, "nothing widened the window");
        crate::tests::test_input::resize_shown_window(&window, 1100, 800);
        pump_until("a wide window", || window.width() > 360);
    }
    let mut findings = crate::a11y::a11y_audit::audit_keyboard_access(form.dialog.upcast_ref());
    if crate::a11y::a11y_audit::backend_available() {
        findings.extend(crate::a11y::a11y_audit::audit_tree(
            form.dialog.upcast_ref(),
        ));
    }
    assert_eq!(findings, Vec::<String>::new());
    form.forget_answers.emit_clicked();
    pump(Duration::from_millis(300));
    assert!(harness.saved()[0].answers.is_empty());
    assert!(!form.forget_answers.is_sensitive());
    form.dialog.close();
    manager.dialog.close();
    pump(Duration::from_millis(500));

    // The next connection asks again, without lcmd being restarted; the
    // password it holds stays, so only the question comes back.
    crate::network::connect_location(&window, Side::Left, &location);
    respond(&wait_dialog(&window, "plugin-choice-question"), "choice-1");
    pump_until("remembered again", || {
        !harness.saved()[0].answers.is_empty()
    });
    window.dispatch(Msg::Navigate(harness.files()));
    pump(Duration::from_millis(500));

    // Saving a form that forgot them does not bring them back.
    let (manager, form) = edit();
    form.forget_answers.emit_clicked();
    pump(Duration::from_millis(300));
    submit(&form);
    assert!(harness.saved()[0].answers.is_empty());
    manager.dialog.close();
    let (manager, form) = edit();
    assert!(!form.answers.is_visible(), "nothing to forget");
    form.dialog.close();
    manager.dialog.close();
    pump(Duration::from_millis(500));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn turning_the_plugin_off_leaves_its_places_in_every_window() {
    let harness = Harness::new("places-off", true);
    let location = harness.save("Work", &[]);
    let root = place("", &location);
    let sub = place("sub", &location);
    let first = harness.window();
    let second = harness.window_showing(root.clone());
    wait_listed(&second, Side::Left, &root, "hello.txt");
    first.dispatch(Msg::Navigate(sub.clone()));
    wait_listed(&first, Side::Left, &sub, "inner.txt");

    let (close, page) = crate::settings::test_open_page(&first, "plugins");
    pump(Duration::from_millis(400));
    let row = widgets::<adw::ExpanderRow>(&page)
        .into_iter()
        .find(|row| row.title() == "Boxes")
        .unwrap();
    assert!(shows(&row, "File system: Test files"));
    widgets::<gtk::Switch>(&row)[0].set_active(false);
    pump(Duration::from_millis(500));
    close();

    let home = Location::local(glib::home_dir());
    pump_until("left the places", || {
        first.location(Side::Left) == harness.files() && second.location(Side::Left) == home
    });
    pump_until("stopped", || !running());

    // The saved location stays and says why it cannot be used.
    net_locations::open(&first);
    pump(Duration::from_millis(300));
    let manager = net_locations::current().unwrap();
    assert!(shows(&manager.list, "The plugin “Boxes” is off"));
    EditForm::open(&manager, Some(location.clone()));
    pump(Duration::from_millis(300));
    let form = manager.form.borrow().clone().unwrap();
    assert!(form.plugin_form().is_none());
    form.name.set_text("Old work");
    submit(&form);
    let saved = harness.saved().remove(0);
    assert_eq!(saved.name, "Old work");
    assert_eq!(saved.settings, location.settings, "settings are kept");
    assert!(!running());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_restored_place_without_its_plugin_starts_nothing_and_says_why() {
    let harness = Harness::new("places-missing", false);
    let location = harness.save("Work", &[]);
    let mut gone = NetworkLocation::new("Gone", "lcmd-plugin://files.test.gone/").unwrap();
    gone.settings.insert("root".into(), "/".into());
    let mut locations = harness.saved();
    locations.push(gone.clone());
    {
        let mut store = harness.store.borrow_mut();
        let store = store.as_mut().unwrap();
        store.set("network.locations", &locations).unwrap();
        store.save().unwrap();
    }
    let window = harness.window_showing(place("", &location));
    pump_until("the failure", || failure(&window, Side::Left).is_some());
    let message = failure(&window, Side::Left).unwrap();
    assert!(message.contains("off"), "{message}");
    assert!(!running());

    net_locations::open(&window);
    pump(Duration::from_millis(300));
    let manager = net_locations::current().unwrap();
    assert!(shows(&manager.list, "The plugin “Boxes” is off"));
    assert!(shows(
        &manager.list,
        "The plugin “test.gone” is not installed"
    ));
    EditForm::open(&manager, Some(gone));
    pump(Duration::from_millis(300));
    let form = manager.form.borrow().clone().unwrap();
    assert!(!form.host.is_visible() && form.plugin_form().is_none());
    manager.delete_location(&locations[1].id);
    pump(Duration::from_millis(300));
    assert_eq!(harness.saved().len(), 1);
    assert!(!running());
}

/// Marks `name` of the active panel and confirms the Copy dialog.
fn copy(window: &LcmdWindow, side: Side, name: &str) {
    window.dispatch(Msg::SwitchActiveTo(side));
    let key = window.with_active_tab(side, |tab| {
        tab.listing
            .entries
            .iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .map(|entry| entry.key())
            .unwrap()
    });
    window.dispatch(Msg::ClearMarks);
    window.dispatch(Msg::ToggleMarkEntry(key));
    pump(Duration::from_millis(100));
    gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
    pump_until("the form", || window.operations().test_has_form());
    let form = window.operations().test_form().unwrap();
    let target = widgets::<gtk::Entry>(&form)
        .into_iter()
        .find(|entry| entry.widget_name() == "transfer-target")
        .unwrap();
    let button = widgets::<gtk::Button>(&form)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Copy"))
        .unwrap();
    assert!(!target.text().is_empty());
    button.emit_clicked();
    pump(Duration::from_millis(300));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn files_are_copied_both_ways_and_a_lost_connection_is_retried() {
    let harness = Harness::new("places-copy", true);
    let fault = harness.at("fault");
    let location = harness.save("Work", &[("fault", &fault)]);
    let root = place("", &location);
    let window = harness.window();
    crate::network::connect_location(&window, Side::Left, &location);
    wait_listed(&window, Side::Left, &root, "hello.txt");

    copy(&window, Side::Left, "hello.txt");
    pump_until("copied out", || {
        std::fs::read_to_string(harness.directory.join("files/hello.txt"))
            .is_ok_and(|text| text == "hello")
    });
    pump_until("idle", || window.operations().test_jobs_idle());
    copy(&window, Side::Right, "local.txt");
    pump_until("copied in", || {
        std::fs::read_to_string(harness.directory.join("place/local.txt"))
            .is_ok_and(|text| text == "local")
    });
    pump_until("idle", || window.operations().test_jobs_idle());

    // A job asks to try again.
    std::fs::write(harness.directory.join("fault"), "read:lost").unwrap();
    std::fs::remove_file(harness.directory.join("files/hello.txt")).unwrap();
    pump_until("listing", || !window.is_loading());
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    window.dispatch(Msg::Refresh);
    pump(Duration::from_millis(500));
    copy(&window, Side::Left, "hello.txt");
    pump_until("the error", || {
        window.operations().test_question().is_some()
    });
    let question = window.operations().test_question().unwrap();
    assert!(question.has_response("retry"));
    std::fs::remove_file(harness.directory.join("fault")).unwrap();
    question.respond("retry");
    pump_until("copied after all", || {
        std::fs::read_to_string(harness.directory.join("files/hello.txt"))
            .is_ok_and(|text| text == "hello")
    });
    pump_until("idle", || window.operations().test_jobs_idle());

    // A panel offers Retry.
    std::fs::write(harness.directory.join("fault"), "list:lost").unwrap();
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.dispatch(Msg::Refresh);
    pump_until("the failure", || failure(&window, Side::Left).is_some());
    std::fs::remove_file(harness.directory.join("fault")).unwrap();
    window.panel(Side::Left).retry_button().emit_clicked();
    wait_listed(&window, Side::Left, &root, "hello.txt");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_viewer_and_the_conflict_question_show_a_place_by_its_name() {
    let harness = Harness::new("places-shown", true);
    std::fs::write(harness.directory.join("place/zażółć.txt"), "there").unwrap();
    std::fs::write(harness.directory.join("files/zażółć.txt"), "here").unwrap();
    let location = harness.save("Work", &[]);
    let root = place("", &location);
    let window = harness.window();
    crate::network::connect_location(&window, Side::Left, &location);
    wait_listed(&window, Side::Left, &root, "zażółć.txt");
    wait_listed(&window, Side::Right, &harness.files(), "zażółć.txt");

    copy(&window, Side::Right, "zażółć.txt");
    pump_until("the conflict", || {
        window.operations().test_question().is_some()
    });
    let question = window.operations().test_question().unwrap();
    assert!(shows(&question, "Work:/zażółć.txt"));
    assert!(!shows(&question, "lcmd-plugin:"));
    question.respond("skip");
    pump_until("idle", || window.operations().test_jobs_idle());

    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    move_cursor(&window, "zażółć.txt");
    gio::prelude::ActionGroupExt::activate_action(&window, "view", None);
    let title = || window.title().unwrap_or_default().to_string();
    pump_until("the viewer", || title().contains("Work:/zażółć.txt"));
    pump_until("the file", || shows(&window, "there"));
    assert!(!shows(&window, "lcmd-plugin:"), "{}", title());
}

/// The "Open with" submenu and the chooser give an application copies of files
/// of a place: of one file, and of the marked ones in one start.
#[cfg(unix)]
#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn open_with_gives_the_application_temporary_copies_of_files_of_a_place() {
    use crate::archives::archive_open::seam;
    use crate::network::gui_tests::ftp_tests::{choose_in_submenu, fake_application};

    let marker = fake_application("%U");
    let harness = Harness::new("places-openwith", true);
    seam::set_base(&harness.directory.join("open"));
    std::fs::write(harness.directory.join("place/other.txt"), "other").unwrap();
    let location = harness.save("Work", &[]);
    let root = place("", &location);
    let window = harness.window();
    crate::network::connect_location(&window, Side::Left, &location);
    wait_listed(&window, Side::Left, &root, "hello.txt");
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    move_cursor(&window, "hello.txt");

    let lines = || -> Vec<String> {
        std::fs::read_to_string(&marker)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let contents = || -> Vec<String> {
        let mut contents: Vec<String> = lines()
            .iter()
            .skip(1)
            .map(|path| {
                assert!(
                    Path::new(path).starts_with(harness.directory.join("open")),
                    "not a temporary copy: {path}"
                );
                std::fs::read_to_string(path).unwrap()
            })
            .collect();
        contents.sort();
        contents
    };
    let question = || {
        let dialogs = window.dialogs();
        (0..dialogs.n_items())
            .find_map(|index| dialogs.item(index).and_downcast::<QuestionDialog>())
    };
    let answer = || {
        pump_until("the question", || question().is_some());
        respond(&question().unwrap(), "open");
        pump_until("the question closed", || question().is_none());
    };

    choose_in_submenu(&window);
    answer();
    pump_until("the application", || lines().len() == 2);
    assert_eq!(contents(), ["hello"]);
    pump_until("idle", || window.operations().test_jobs_idle());

    std::fs::remove_file(&marker).unwrap();
    gio::prelude::ActionGroupExt::activate_action(&window, "mark-all", None);
    pump(Duration::from_millis(100));
    move_cursor(&window, "hello.txt");
    choose_in_submenu(&window);
    answer();
    pump_until("the application", || lines().len() == 3);
    pump(Duration::from_millis(500));
    assert_eq!(lines().len(), 3, "one start: {:?}", lines());
    assert_eq!(contents(), ["hello", "other"]);
    pump_until("idle", || window.operations().test_jobs_idle());

    // The chooser takes the same files.
    let targets = crate::launch::open_with::targets(&window);
    assert_eq!(targets.len(), 2);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_path_bar_and_bookmarks_know_a_place_by_its_name() {
    let harness = Harness::new("places-names", true);
    let location = harness.save("Work", &[]);
    let sub = place("sub", &location);
    let window = harness.window();

    window.edit_path();
    let entry = window.path_entry();
    entry.set_text("Work:/sub");
    entry.emit_activate();
    wait_listed(&window, Side::Left, &sub, "inner.txt");
    assert_eq!(window.path_entry().text(), "Work:/sub");
    // The free space under the list names the place as the path bar does.
    pump_until("the free space", || {
        !window.panel(Side::Left).space_info().is_empty()
    });
    let info = window.panel(Side::Left).space_info();
    assert!(info.starts_with("Work:/sub "), "{info}");

    crate::places::bookmarks::add_current(&window, Side::Left);
    pump(Duration::from_millis(300));
    let bookmarks = harness
        .store
        .borrow()
        .as_ref()
        .unwrap()
        .config()
        .places
        .bookmarks
        .clone();
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(
        bookmarks[0].location,
        sub.to_string(),
        "the address is kept"
    );

    // Network places are not searched: from one the search starts elsewhere.
    crate::search::search_window::open(&window);
    pump_until("the search", || {
        crate::search::search_window::last_window().is_some()
    });
    pump(Duration::from_millis(500));
    let builder = crate::search::search_window::last_window().unwrap().0;
    let searched: gtk::Entry = crate::search::search_fields::widget(&builder, "root");
    assert!(!searched.text().contains("Work") && !searched.text().contains("lcmd-plugin"));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_file_system_without_fields_just_opens() {
    let harness = Harness::new("places-own", true);
    let window = harness.window();
    let own = Location::Remote {
        uri: lcmd_core::plugins::PluginPlace::root(ID, "own", None).to_uri(),
    };
    window.edit_path();
    let entry = window.path_entry();
    entry.set_text("Own:/");
    entry.emit_activate();
    wait_listed(&window, Side::Left, &own, "from the plugin.txt");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a11y_audit_places_dialogs() {
    use crate::a11y::a11y_audit;

    assert!(a11y_audit::backend_available());
    let harness = Harness::new("places-a11y", true);
    let login = harness.at("password");
    let location = harness.save("Work", &[("login", &login), ("certificate", "ab:cd")]);
    let window = harness.window();
    let form = add_form(&window, "Test files (Boxes)");
    let mut findings = a11y_audit::audit_tree(form.dialog.upcast_ref());
    findings.extend(a11y_audit::audit_keyboard_access(form.dialog.upcast_ref()));
    assert_eq!(findings, Vec::<String>::new());
    form.dialog.close();
    net_locations::current().unwrap().dialog.close();
    pump(Duration::from_millis(500));

    let audit = |question: &QuestionDialog| {
        let dialog: adw::Dialog = question.clone().upcast();
        let mut findings = a11y_audit::audit_question_dialog(&dialog);
        findings.extend(a11y_audit::audit_tree(dialog.upcast_ref()));
        assert_eq!(findings, Vec::<String>::new());
    };
    crate::network::connect_location(&window, Side::Left, &location);
    let question = wait_dialog(&window, "plugin-password-question");
    audit(&question);
    log_in(&question, PASSWORD, false);
    let question = wait_dialog(&window, "plugin-choice-question");
    audit(&question);
    respond(&question, "cancel");
    assert_eq!(window.location(Side::Left), harness.files());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_dialogs_of_places_fit_a_narrow_window() {
    let harness = Harness::new("places-narrow", true);
    let login = harness.at("password");
    let location = harness.save(
        "A place with a rather long name",
        &[("login", &login), ("certificate", "ab:cd")],
    );
    let window = harness.window();
    crate::tests::test_input::resize_shown_window(&window, 360, 720);
    pump_until("a narrow window", || window.width() <= 360);
    let form = add_form(&window, "Test files (Boxes)");
    screenshot(&window, "places-narrow-form");
    form.dialog.close();
    net_locations::current().unwrap().dialog.close();
    pump(Duration::from_millis(500));
    crate::network::connect_location(&window, Side::Left, &location);
    let question = wait_dialog(&window, "plugin-password-question");
    screenshot(&window, "places-narrow-password");
    log_in(&question, PASSWORD, true);
    let question = wait_dialog(&window, "plugin-choice-question");
    screenshot(&window, "places-narrow-choice");
    respond(&question, "choice-1");
    wait_listed(&window, Side::Left, &place("", &location), "hello.txt");
    screenshot(&window, "places-narrow-panel");
    assert!(window.width() <= 360, "nothing widened the window");
}

fn toasts(window: &LcmdWindow) -> Vec<String> {
    fn find(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
        let inside = inside || widget.css_name() == "toast";
        if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            find(&current, inside, found);
            child = current.next_sibling();
        }
    }
    let mut found = Vec::new();
    find(window.upcast_ref(), false, &mut found);
    found
}

fn enabled(window: &LcmdWindow, action: &str) -> bool {
    gio::prelude::ActionMapExt::lookup_action(window, action)
        .unwrap()
        .is_enabled()
}

fn key_of(window: &LcmdWindow, name: &str) -> lcmd_core::EntryKey {
    window.with_active_tab(Side::Left, |tab| {
        tab.listing
            .entries
            .iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .map(|entry| entry.key())
            .unwrap()
    })
}

/// Moves the cursor of the left panel as the user does.
fn move_cursor(window: &LcmdWindow, name: &str) {
    let panel = window.panel(Side::Left);
    let row = || {
        (0..panel.selection().n_items()).find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
    };
    // A job that has just ended re-reads the folder.
    pump_until("the row of the cursor", || row().is_some());
    panel.selection().set_selected(row().unwrap());
    panel.focus_cursor_row();
    pump(Duration::from_millis(200));
}

fn any_question(window: &LcmdWindow) -> Option<QuestionDialog> {
    let dialogs = window.dialogs();
    (0..dialogs.n_items()).find_map(|index| dialogs.item(index).and_downcast::<QuestionDialog>())
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn folders_that_cannot_be_deleted_are_refused_and_the_question_says_what_deleting_does() {
    let harness = Harness::new("places-kept", true);
    let mut location = harness.save("Work", &[]);
    location.uri = location
        .uri
        .replace("files.test.python", "kept.test.python");
    {
        let mut store = harness.store.borrow_mut();
        let store = store.as_mut().unwrap();
        store
            .set("network.locations", vec![location.clone()])
            .unwrap();
        store.save().unwrap();
    }
    let root = place("", &location);
    let window = harness.window();
    crate::network::connect_location(&window, Side::Left, &location);
    wait_listed(&window, Side::Left, &root, "hello.txt");
    window.dispatch(Msg::SwitchActiveTo(Side::Left));

    // Greyed out while only folders would be acted on; the cursor is enough.
    move_cursor(&window, "sub");
    pump_until("greyed out", || !enabled(&window, "delete"));
    assert!(!enabled(&window, "delete-permanent") && !enabled(&window, "move"));
    assert!(enabled(&window, "copy"), "copying out stays possible");
    screenshot(&window, "places-kept-folder");
    move_cursor(&window, "hello.txt");
    pump_until("offered again", || enabled(&window, "delete"));
    assert!(enabled(&window, "move"));

    // With a file among them the command explains itself, before any question.
    for name in ["hello.txt", "sub"] {
        window.dispatch(Msg::ToggleMarkEntry(key_of(&window, name)));
    }
    pump(Duration::from_millis(200));
    for (action, reason) in [
        ("delete", "Folders cannot be deleted here"),
        ("move", "Folders cannot be moved from here"),
    ] {
        assert!(enabled(&window, action));
        gio::prelude::ActionGroupExt::activate_action(&window, action, None);
        pump_until(reason, || {
            toasts(&window).iter().any(|text| text.contains(reason))
        });
        assert!(any_question(&window).is_none() && !window.operations().test_has_form());
    }
    screenshot(&window, "places-kept-refused");
    assert!(harness.directory.join("place/hello.txt").exists());
    assert!(harness.directory.join("place/sub/inner.txt").exists());

    // A file alone: the plugin's words instead of "permanently".
    window.dispatch(Msg::ClearMarks);
    move_cursor(&window, "hello.txt");
    pump(Duration::from_millis(200));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    pump_until("the question", || any_question(&window).is_some());
    pump(Duration::from_millis(200));
    let question = any_question(&window).unwrap();
    assert_eq!(question.heading().as_deref(), Some("Delete 1 item?"));
    assert_eq!(
        question.body(),
        "hello.txt\n\nItems are only marked <here>; the server removes them."
    );
    let labels: Vec<_> = widgets::<gtk::Button>(&question)
        .into_iter()
        .filter_map(|button| button.label())
        .collect();
    assert!(labels.iter().any(|label| label == "Delete"), "{labels:?}");
    assert!(!labels.iter().any(|label| label.contains("permanently")));
    screenshot(&window, "places-kept-question");
    respond(&question, "delete");
    pump_until("deleted", || {
        !harness.directory.join("place/hello.txt").exists()
    });
}

#[path = "connection_form_tests.rs"]
mod connection_form_tests;

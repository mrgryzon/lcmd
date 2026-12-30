//! GUI tests of the form a command of a plugin shows, with the plugin of
//! `crates/lcmd-plugin/tests/python/forms_plugin.py`: every kind of field,
//! conditions and defaults while typing, errors, every way to cancel, the last
//! answers and a hostile form. Ignored: each runs in its own process on an
//! isolated X11 display, with its own data folder.
//!
//! `LCMD_SHOT_DIR=DIR` also saves pictures of the form.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::plugins::{Origin, find_plugins, standard_folders};
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;
use serde_json::{Value, json};

use crate::tests::patience::PATIENCE;
use crate::tests::tab_stops::tab_stops;
use crate::window::{LcmdWindow, WindowOptions};

pub(crate) const ID: &str = "test.forms";
const PASSWORD: &str = "s3cret of a form";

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

fn press(keys: &str) {
    let status = crate::tests::test_input::command("send_keys")
        .arg(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    pump(Duration::from_millis(250));
}

fn plugin_folder() -> PathBuf {
    standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path
        .join(ID)
}

/// Puts the plugin into the user's plugin folder of the test.
fn install() {
    assert!(
        std::env::var_os("XDG_DATA_HOME").is_some(),
        "GUI tests run with their own data folder (tools/test-in-container.sh)"
    );
    let folder = plugin_folder();
    std::fs::create_dir_all(&folder).unwrap();
    let manifest = format!(
        "id = \"{ID}\"\n{}",
        include_str!("../../../../lcmd-plugin/tests/python/forms.toml")
    );
    for (name, text) in [
        ("plugin.toml", manifest.as_str()),
        (
            "forms_plugin.py",
            include_str!("../../../../lcmd-plugin/tests/python/forms_plugin.py"),
        ),
        (
            "lcmd_plugin.py",
            include_str!("../../../../../plugins/python/lcmd_plugin.py"),
        ),
        ("script.json", "{}"),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
}

/// Installs the plugin and turns it on in `window`.
pub(crate) fn turn_on(window: &LcmdWindow) {
    install();
    let found = find_plugins(&standard_folders())
        .into_iter()
        .find(|plugin| plugin.id == ID)
        .expect("the plugin");
    let mut plugins = window.config_snapshot().plugins;
    plugins.turn_on(&found);
    window
        .save_config_setting("plugins.trusted", &plugins.trusted)
        .unwrap();
    crate::plugins::apply(&plugins);
    pump(Duration::from_millis(300));
}

/// What the command does next: shows these forms, one after the other.
pub(crate) fn script(forms: &[Value]) {
    let steps: Vec<Value> = forms
        .iter()
        .map(|params| json!({"method": "form", "params": params}))
        .collect();
    write_script(&json!({"command.run": {"steps": steps}}));
}

fn write_script(script: &Value) {
    std::fs::write(plugin_folder().join("script.json"), script.to_string()).unwrap();
}

pub(crate) fn run_command(window: &LcmdWindow) {
    gio::prelude::ActionGroupExt::activate_action(
        window,
        lcmd_app::command_surfaces::DYNAMIC_ACTION,
        Some(&format!("plugin.{ID}.go").to_variant()),
    );
}

/// The answers each ended command got for its forms, oldest first.
fn answers() -> Vec<Vec<Value>> {
    std::fs::read_to_string(plugin_folder().join("got.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["answers"].clone())
        .map(|answers| answers.as_array().unwrap().clone())
        .collect()
}

/// A field of every kind.
pub(crate) fn every_kind() -> Value {
    json!({
        "key": "all",
        "text": "3 pictures",
        "ok": "Resize",
        "groups": [
            {"id": "output", "label": "Output"},
            {"id": "more", "label": "Advanced", "advanced": true},
        ],
        "fields": [
            {"key": "name", "type": "text", "label": "Name", "required": true,
             "help": "Used for the new files."},
            {"key": "edge", "type": "number", "label": "Longest side (pixels)",
             "default": 1600, "min": 16, "max": 20000},
            {"key": "format", "type": "choice", "label": "Format", "default": "same",
             "choices": [{"value": "same", "label": "Same as before"},
                         {"value": "jpeg", "label": "JPEG"}]},
            {"key": "to", "type": "choices", "label": "Encrypt for", "choices": [
                {"value": "ann", "label": "Ann Example"},
                {"value": "ben", "label": "Ben Example"}]},
            {"key": "sign", "type": "bool", "label": "Sign with my key"},
            {"key": "passphrase", "type": "secret", "label": "Passphrase"},
            {"key": "target", "type": "text", "browse": "folder", "label": "Save in",
             "group": "output"},
            {"key": "key_file", "type": "text", "browse": "file", "label": "Key file",
             "group": "output"},
            {"key": "since", "type": "text", "format": "date", "label": "Since",
             "group": "output"},
            {"key": "word", "type": "text", "label": "Search for",
             "suggest": ["invoice", "receipt", "reminder"], "group": "output"},
            {"key": "note", "type": "text", "lines": 3, "label": "Note", "group": "more"},
        ],
    })
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    app: adw::Application,
}

impl Harness {
    fn new(name: &str) -> Self {
        Self::sized(name, 1100, 800)
    }

    fn sized(name: &str, width: i32, height: i32) -> Self {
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
        std::fs::create_dir_all(directory.join("work/sub")).unwrap();
        std::fs::write(directory.join("work/a.txt"), "alpha").unwrap();
        crate::network::credentials::set_config_dir(Some(directory.join("config")));
        let window = Self::window(&app, &directory, width, height);
        turn_on(&window);
        // A panel that is slow to read its folder says so ("Reading… work"):
        // that must be over before a test listens for what a form says.
        pump_until("both folders read", || {
            let state = window.state_snapshot();
            [Side::Left, Side::Right].into_iter().all(|side| {
                matches!(
                    state.panel(side).active_tab().load,
                    lcmd_core::LoadState::Loaded { .. }
                )
            })
        });
        crate::a11y::take_announcements();
        Self {
            window,
            directory,
            app,
        }
    }

    fn window(app: &adw::Application, directory: &std::path::Path, w: i32, h: i32) -> LcmdWindow {
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let work = Location::local(directory.join("work"));
        let window = LcmdWindow::new(
            app,
            AppState::new(work.clone(), work),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(w, h);
        window.present();
        pump_until("listing", || !window.is_loading());
        pump(Duration::from_millis(400));
        window.panel(Side::Left).focus_list();
        window
    }

    /// Runs the command and waits for its first form.
    fn open(&self) -> adw::Dialog {
        run_command(&self.window);
        wait_form(&self.window)
    }

    fn jobs(&self) -> usize {
        self.window.operations().job_count()
    }

    /// Waits for the command to end and returns what its forms answered.
    #[track_caller]
    fn answered(&self, commands: usize) -> Vec<Value> {
        pump_until("the end of the command", || answers().len() == commands);
        pump_until("no job", || self.jobs() == 0);
        answers().pop().unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        crate::plugins::shutdown();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn form_of(window: &LcmdWindow) -> Option<adw::Dialog> {
    window
        .visible_dialog()
        .filter(|dialog| dialog.widget_name() == "plugin-form" && dialog.is_mapped())
}

#[track_caller]
fn wait_form(window: &LcmdWindow) -> adw::Dialog {
    pump_until("the form", || form_of(window).is_some());
    pump(Duration::from_millis(500));
    form_of(window).unwrap()
}

#[track_caller]
fn wait_closed(window: &LcmdWindow) {
    pump_until("the form to close", || window.visible_dialog().is_none());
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

fn row(dialog: &adw::Dialog, key: &str) -> gtk::Widget {
    let name = format!("plugin-field-{key}");
    widgets::<gtk::Widget>(dialog)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .unwrap_or_else(|| panic!("no row {key}"))
}

#[track_caller]
fn part<T: IsA<gtk::Widget>>(dialog: &adw::Dialog, key: &str) -> T {
    widgets::<T>(&row(dialog, key))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("the row {key} has no such widget"))
}

fn entry(dialog: &adw::Dialog, key: &str) -> gtk::Entry {
    part(dialog, key)
}

fn error_at(dialog: &adw::Dialog, key: &str) -> Option<String> {
    widgets::<gtk::Label>(&row(dialog, key))
        .into_iter()
        .find(|label| label.widget_name() == "plugin-field-error" && label.is_visible())
        .map(|label| label.text().to_string())
}

fn button(dialog: &adw::Dialog, name: &str) -> gtk::Button {
    widgets::<gtk::Button>(dialog)
        .into_iter()
        .find(|button| button.widget_name() == name)
        .unwrap()
}

fn accept(dialog: &adw::Dialog) {
    button(dialog, "plugin-form-ok").emit_clicked();
    pump(Duration::from_millis(200));
}

/// Whether the focus of the window is in the row of `key`.
fn focus_in(window: &LcmdWindow, dialog: &adw::Dialog, key: &str) -> bool {
    let row = row(dialog, key);
    gtk::prelude::GtkWindowExt::focus(window)
        .is_some_and(|focus| focus == row || focus.is_ancestor(&row))
}

fn labels(dialog: &adw::Dialog) -> Vec<String> {
    widgets::<gtk::Label>(dialog)
        .iter()
        .map(|label| label.text().to_string())
        .collect()
}

fn check(dialog: &adw::Dialog, label: &str) -> gtk::CheckButton {
    widgets::<gtk::CheckButton>(dialog)
        .into_iter()
        .find(|check| {
            widgets::<gtk::Label>(check)
                .iter()
                .any(|text| text.text() == label)
        })
        .unwrap_or_else(|| panic!("no check box {label}"))
}

/// A picture of the window with its dialog, when `LCMD_SHOT_DIR` is set.
fn shot(window: &LcmdWindow, name: &str) {
    let Some(directory) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    pump(Duration::from_millis(500));
    crate::devtools::window_texture(window)
        .expect("a picture")
        .save_to_png(PathBuf::from(directory).join(format!("{name}.png")))
        .unwrap();
}

/// The calendar of the date field and the list of the suggestions.
fn pick_a_date_and_a_suggestion(harness: &Harness, dialog: &adw::Dialog) {
    // The calendar writes the date.
    let calendar_button: gtk::MenuButton = part(dialog, "since");
    calendar_button.popup();
    pump(Duration::from_millis(400));
    let popover = calendar_button.popover().unwrap();
    let calendar = popover.child().and_downcast::<gtk::Calendar>().unwrap();
    // Enter takes the day that is selected when the calendar opens.
    assert_eq!(entry(dialog, "since").text(), "");
    let preselected = calendar.date().format("%Y-%m-%d").unwrap();
    press("Return");
    assert!(!popover.is_visible());
    assert_eq!(entry(dialog, "since").text(), preselected);

    calendar_button.popup();
    pump(Duration::from_millis(400));
    calendar.select_day(&glib::DateTime::from_local(2026, 1, 31, 12, 0, 0.0).unwrap());
    press("Return");
    assert!(!popover.is_visible());
    assert_eq!(entry(dialog, "since").text(), "2026-01-31");

    // Typing offers what fits; other text stays allowed.
    let word = entry(dialog, "word");
    word.grab_focus();
    press("i");
    press("n");
    let suggestions = || {
        widgets::<gtk::Popover>(&row(dialog, "word"))
            .into_iter()
            .any(|popover| popover.is_visible())
    };
    pump_until("the suggestions", suggestions);
    press("Down");
    press("Return");
    assert_eq!(word.text(), "invoice");
    assert!(!suggestions());
    assert!(form_of(&harness.window).is_some(), "Enter only picked");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn tab_reaches_every_field_of_a_command_form() {
    let harness = Harness::new("form-tab");
    script(&[every_kind()]);
    let dialog = harness.open();
    for expander in widgets::<adw::ExpanderRow>(&dialog) {
        expander.set_expanded(true);
    }
    pump(Duration::from_millis(800));
    let fields: Vec<gtk::Widget> = widgets::<gtk::Widget>(&dialog)
        .into_iter()
        .filter(|widget| widget.widget_name().starts_with("plugin-field-"))
        .filter(|widget| widget.widget_name() != "plugin-field-error" && widget.is_mapped())
        .collect();
    assert!(fields.len() > 5, "{fields:?}");
    for direction in [
        gtk::DirectionType::TabForward,
        gtk::DirectionType::TabBackward,
    ] {
        let stops = tab_stops(&entry(&dialog, "name"), direction);
        for field in &fields {
            assert!(
                stops
                    .iter()
                    .any(|stop| stop == field || stop.is_ancestor(field)),
                "{direction:?}: Tab went past {}",
                field.widget_name()
            );
        }
    }
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn every_kind_gives_its_value_and_comes_back_without_the_password() {
    let harness = Harness::new("form-kinds");
    script(&[every_kind()]);
    let dialog = harness.open();
    let shown = labels(&dialog);
    for wanted in [
        "Go",
        "Plugin “Forms”",
        "3 pictures",
        "Used for the new files.",
        "Sent to the plugin “Forms”.",
    ] {
        assert!(
            shown.iter().any(|label| label == wanted),
            "{wanted}: {shown:?}"
        );
    }
    let ok = button(&dialog, "plugin-form-ok");
    assert_eq!(widgets::<gtk::Label>(&ok)[0].text(), "Resize");
    assert!(focus_in(&harness.window, &dialog, "name"));

    entry(&dialog, "name").set_text("holiday");
    let format: gtk::DropDown = part(&dialog, "format");
    format.set_selected(1);
    check(&dialog, "Ben Example").set_active(true);
    part::<gtk::Switch>(&dialog, "sign").set_active(true);
    part::<gtk::PasswordEntry>(&dialog, "passphrase").set_text(PASSWORD);
    entry(&dialog, "target").set_text("/tmp/small");
    entry(&dialog, "key_file").set_text("/tmp/key");

    pick_a_date_and_a_suggestion(&harness, &dialog);

    // A file field takes what the chooser gives.
    let chooser_button = widgets::<gtk::Button>(&row(&dialog, "target"))
        .into_iter()
        .find(|button| button.widget_name() == "plugin-form-browse")
        .unwrap();
    assert_eq!(chooser_button.tooltip_text().unwrap(), "Choose a folder");

    let advanced = widgets::<adw::ExpanderRow>(&dialog).remove(0);
    assert!(!advanced.is_expanded(), "advanced fields are folded");
    advanced.set_expanded(true);
    pump(Duration::from_millis(400));
    let note: gtk::TextView = part(&dialog, "note");
    note.buffer().set_text("first");
    note.grab_focus();
    let buffer = note.buffer();
    buffer.place_cursor(&buffer.end_iter());
    press("Return");
    press("b");
    assert!(form_of(&harness.window).is_some(), "Enter is a new line");

    let passphrase: gtk::PasswordEntry = part(&dialog, "passphrase");
    entry(&dialog, "name").grab_focus();
    press("Return");
    wait_closed(&harness.window);
    assert_eq!(passphrase.text(), "", "cleared as the dialog closes");

    let got = harness.answered(1);
    assert_eq!(
        got[0]["values"],
        json!({
            "name": "holiday", "edge": 1600, "format": "jpeg", "to": ["ben"], "sign": true,
            "passphrase": PASSWORD, "target": "/tmp/small", "key_file": "/tmp/key",
            "since": "2026-01-31", "word": "invoice", "note": "first\nb",
        })
    );

    // The next time the answers are there, but not the password.
    script(&[every_kind()]);
    let dialog = harness.open();
    assert_eq!(entry(&dialog, "name").text(), "holiday");
    assert_eq!(part::<gtk::DropDown>(&dialog, "format").selected(), 1);
    assert!(check(&dialog, "Ben Example").is_active());
    assert!(!check(&dialog, "Ann Example").is_active());
    assert!(part::<gtk::Switch>(&dialog, "sign").is_active());
    assert_eq!(part::<gtk::PasswordEntry>(&dialog, "passphrase").text(), "");
    assert_eq!(entry(&dialog, "since").text(), "2026-01-31");
    assert!(
        focus_in(&harness.window, &dialog, "passphrase"),
        "the first empty one"
    );
    let saved: String = std::fs::read_dir(harness.directory.join("config"))
        .unwrap()
        .filter_map(|file| std::fs::read_to_string(file.unwrap().path()).ok())
        .collect();
    assert!(saved.contains("holiday"), "{saved}");
    assert!(!saved.contains(PASSWORD));
    press("Escape");
    wait_closed(&harness.window);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn conditions_and_defaults_follow_until_the_user_types() {
    let harness = Harness::new("form-conditions");
    let form = json!({"key": "server", "fields": [
        {"key": "security", "type": "choice", "label": "Security", "default": "tls",
         "choices": [{"value": "tls", "label": "TLS"}, {"value": "starttls", "label": "STARTTLS"}]},
        {"key": "port", "type": "number", "label": "Port",
         "default_when": [{"field": "security", "is": ["tls"], "value": 993},
                          {"field": "security", "is": ["starttls"], "value": 143}]},
        {"key": "check", "type": "bool", "label": "Check the certificate", "default": true,
         "show_if": {"field": "security", "is": ["starttls"]}},
        {"key": "name", "type": "text", "label": "Certificate name", "required": true,
         "show_if": {"field": "check", "is": [true]}, "group": "extra"},
    ], "groups": [{"id": "extra", "label": "Certificate"}]});
    script(std::slice::from_ref(&form));
    let dialog = harness.open();
    let security: gtk::DropDown = part(&dialog, "security");
    let port = entry(&dialog, "port");
    assert_eq!(port.text(), "993");
    assert!(!row(&dialog, "check").is_mapped() && !row(&dialog, "name").is_mapped());
    let certificate = || {
        widgets::<adw::PreferencesGroup>(&dialog)
            .into_iter()
            .find(|group| group.title() == "Certificate")
            .unwrap()
            .is_visible()
    };
    assert!(!certificate(), "a list without a shown field is gone");

    security.set_selected(1);
    pump(Duration::from_millis(400));
    assert_eq!(port.text(), "143");
    assert!(row(&dialog, "check").is_mapped() && row(&dialog, "name").is_mapped());
    assert!(certificate());
    part::<gtk::Switch>(&dialog, "check").set_active(false);
    assert!(!row(&dialog, "name").is_visible());

    // Typed: no default replaces it.
    port.grab_focus();
    press("Control_L+a");
    press("7");
    security.set_selected(0);
    pump(Duration::from_millis(200));
    assert_eq!(port.text(), "7");
    security.set_selected(1);
    assert_eq!(port.text(), "7");

    // A hidden required field asks for nothing, and hidden ones are not sent.
    security.set_selected(0);
    accept(&dialog);
    wait_closed(&harness.window);
    assert_eq!(
        harness.answered(1)[0]["values"],
        json!({"security": "tls", "port": 7})
    );

    // A last answer that was a default still follows; one that was not stays.
    script(std::slice::from_ref(&form));
    let dialog = harness.open();
    assert_eq!(entry(&dialog, "port").text(), "7");
    part::<gtk::DropDown>(&dialog, "security").set_selected(1);
    assert_eq!(entry(&dialog, "port").text(), "7");
    entry(&dialog, "port").set_text("993");
    part::<gtk::DropDown>(&dialog, "security").set_selected(0);
    accept(&dialog);
    harness.answered(2);
    script(&[form]);
    let dialog = harness.open();
    part::<gtk::DropDown>(&dialog, "security").set_selected(1);
    assert_eq!(entry(&dialog, "port").text(), "143");
    press("Escape");
    wait_closed(&harness.window);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn errors_are_at_their_fields_and_what_was_typed_stays() {
    let harness = Harness::new("form-errors");
    let form = json!({"key": "resize", "groups": [{"id": "more", "label": "More", "advanced": true}],
    "fields": [
        {"key": "title", "type": "text", "label": "Title", "help": "Of the pictures."},
        {"key": "edge", "type": "number", "label": "Longest side", "min": 16, "max": 20000,
         "required": true},
        {"key": "since", "type": "text", "format": "date", "label": "Since"},
        {"key": "to", "type": "choices", "label": "For", "required": true,
         "choices": [{"value": "a", "label": "Ann"}]},
        {"key": "quality", "type": "number", "label": "Quality", "group": "more"},
    ]});
    let mut again = form.clone();
    again["values"] = json!({"title": "old", "edge": 100, "to": ["a"], "quality": 3});
    again["errors"] = json!({"since": "Nothing is that old.", "quality": "Too good."});
    script(&[form, again]);
    let dialog = harness.open();
    let announced = crate::a11y::take_announcements();
    assert!(announced.is_empty(), "{announced:?}");

    entry(&dialog, "title").set_text("kept");
    accept(&dialog);
    assert_eq!(error_at(&dialog, "edge").unwrap(), "Enter “Longest side”.");
    assert!(focus_in(&harness.window, &dialog, "edge"));
    assert_eq!(
        crate::a11y::take_announcements(),
        ["Longest side: Enter “Longest side”."]
    );
    assert!(entry(&dialog, "edge").has_css_class("error"));

    // Typing takes the error away.
    entry(&dialog, "edge").set_text("5");
    assert_eq!(error_at(&dialog, "edge"), None);
    assert!(!entry(&dialog, "edge").has_css_class("error"));
    press("Return");
    // Enter presses the button, which takes a moment to act.
    pump_until("the error", || error_at(&dialog, "edge").is_some());
    assert_eq!(
        error_at(&dialog, "edge").unwrap(),
        "“Longest side” must be a whole number from 16 to 20000."
    );
    entry(&dialog, "edge").set_text("100");
    entry(&dialog, "since").set_text("2026-02-30");
    accept(&dialog);
    assert_eq!(
        error_at(&dialog, "since").unwrap(),
        "“Since” must be a date as year-month-day, such as 2026-01-31."
    );
    entry(&dialog, "since").set_text("");
    accept(&dialog);
    assert_eq!(
        error_at(&dialog, "to").unwrap(),
        "Choose at least one entry of “For”."
    );
    assert!(
        focus_in(&harness.window, &dialog, "to"),
        "the list takes it"
    );
    check(&dialog, "Ann").set_active(true);
    assert_eq!(error_at(&dialog, "to"), None);
    crate::a11y::take_announcements();
    accept(&dialog);

    // The plugin's own errors, in the form as it gave it back.
    pump_until("the second form", || {
        form_of(&harness.window).is_some_and(|form| form != dialog)
    });
    let dialog = wait_form(&harness.window);
    assert_eq!(entry(&dialog, "title").text(), "old");
    assert_eq!(error_at(&dialog, "since").unwrap(), "Nothing is that old.");
    assert_eq!(error_at(&dialog, "quality").unwrap(), "Too good.");
    assert!(
        widgets::<adw::ExpanderRow>(&dialog)[0].is_expanded(),
        "a folded field with an error is shown"
    );
    assert!(
        focus_in(&harness.window, &dialog, "since"),
        "the first error"
    );
    assert_eq!(
        crate::a11y::take_announcements(),
        ["Since: Nothing is that old.\nQuality: Too good."]
    );
    shot(&harness.window, "form-errors");
    accept(&dialog);
    let got = harness.answered(1);
    assert_eq!(got[0]["values"]["title"], "kept");
    assert_eq!(got[1]["values"]["title"], "old");
}

/// A required field, so that the form cannot be accepted by the way.
fn one_field() -> Value {
    json!({"key": "one", "fields": [
        {"key": "name", "type": "text", "label": "Name"},
        {"key": "password", "type": "secret", "label": "Password"},
    ]})
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn every_way_to_cancel_closes_the_form() {
    let harness = Harness::new("form-cancel");
    let cancelled = json!([{"error": "cancelled"}]);
    let mut ended = 0;
    let mut open = |what: &str| {
        script(&[one_field()]);
        let dialog = harness.open();
        let password: gtk::PasswordEntry = part(&dialog, "password");
        password.set_text(PASSWORD);
        ended += 1;
        eprintln!("cancel: {what}");
        (dialog, password, ended)
    };

    let (dialog, password, count) = open("the button");
    button(&dialog, "plugin-form-cancel").emit_clicked();
    wait_closed(&harness.window);
    assert_eq!(password.text(), "");
    assert_eq!(Value::from(harness.answered(count)), cancelled);

    let (dialog, password, count) = open("Escape");
    let closed = dialog.downgrade();
    drop((dialog, password));
    press("Escape");
    wait_closed(&harness.window);
    pump_until("the dialog to be freed", || closed.upgrade().is_none());
    assert_eq!(Value::from(harness.answered(count)), cancelled);

    // The job or the plugin ending: the plugin hears nothing of it any more.
    let (_, password, _) = open("the job");
    let jobs = harness.window.operations();
    jobs.cancel_plugin_commands(&[ID.to_owned()].into());
    wait_closed(&harness.window);
    assert_eq!(password.text(), "");
    pump_until("no job", || harness.jobs() == 0);

    let (_, _, _) = open("turning the plugin off");
    let mut config = harness.window.config_snapshot().plugins;
    config.turn_off(ID);
    crate::plugins::apply(&config);
    wait_closed(&harness.window);
    pump_until("no job", || harness.jobs() == 0);
    turn_on(&harness.window);

    write_script(&json!({"command.run": {"exit_after": 2, "steps": [
        {"method": "form", "params": one_field()}]}}));
    let dialog = harness.open();
    assert!(dialog.is_mapped());
    wait_closed(&harness.window);
    pump_until("no job", || harness.jobs() == 0);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_form_closes_with_its_window() {
    let harness = Harness::new("form-window");
    let second = Harness::window(&harness.app, &harness.directory, 900, 700);
    pump(Duration::from_millis(300));
    script(&[one_field()]);
    second.present();
    run_command(&second);
    wait_form(&second);
    assert!(form_of(&harness.window).is_none(), "where it was started");
    second.close();
    pump(Duration::from_millis(500));
    // libadwaita may close the dialog first and the window at the next try.
    if second.is_visible() {
        second.close();
    }
    pump_until("the end of the command", || answers().len() == 1);
    assert_eq!(
        Value::from(answers().remove(0)),
        json!([{"error": "cancelled"}])
    );
    pump_until("no job", || harness.jobs() == 0);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn two_commands_show_their_forms_one_after_the_other() {
    let harness = Harness::new("form-two");
    script(&[one_field()]);
    let first = harness.open();
    run_command(&harness.window);
    pump_until("the second job", || harness.jobs() == 2);
    pump(Duration::from_secs(1));
    assert_eq!(harness.window.dialogs().n_items(), 1, "one at a time");
    entry(&first, "name").set_text("first");
    accept(&first);
    pump_until("the second form", || {
        form_of(&harness.window).is_some_and(|form| form != first)
    });
    let second = wait_form(&harness.window);
    entry(&second, "name").set_text("second");
    accept(&second);
    pump_until("both ends", || answers().len() == 2);
    let names: Vec<Value> = answers()
        .iter()
        .map(|answers| answers[0]["values"]["name"].clone())
        .collect();
    assert_eq!(names, ["first", "second"]);

    // One that waits for its turn can be cancelled as well.
    harness.answered(2);
    let first = harness.open();
    run_command(&harness.window);
    pump_until("the second job", || harness.jobs() == 2);
    pump(Duration::from_millis(500));
    harness
        .window
        .operations()
        .cancel_plugin_commands(&[ID.to_owned()].into());
    pump_until("no job", || harness.jobs() == 0);
    wait_closed(&harness.window);
    pump_until("the first form to go", || !first.is_mapped());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_keyboard_goes_through_the_form() {
    let harness = Harness::new("form-keys");
    script(&[every_kind()]);
    let dialog = harness.open();
    let order = [
        "name",
        "edge",
        "format",
        "to",
        "to",
        "sign",
        "passphrase",
        "target",
        "target",
        "key_file",
        "key_file",
        "since",
        "since",
        "word",
        "word",
    ];
    assert!(focus_in(&harness.window, &dialog, "name"));
    press("x");
    let mut visited = vec!["name".to_owned()];
    for _ in 0..40 {
        press("Tab");
        let Some(key) = order
            .iter()
            .find(|key| focus_in(&harness.window, &dialog, key))
        else {
            break;
        };
        visited.push((*key).to_owned());
    }
    let mut once = visited.clone();
    once.dedup();
    let mut wanted = order.to_vec();
    wanted.dedup();
    assert_eq!(once, wanted, "{visited:?}");

    // Arrows move in the list, Space checks, Enter accepts.
    check(&dialog, "Ann Example").grab_focus();
    press("space");
    assert!(check(&dialog, "Ann Example").is_active());
    press("Down");
    press("space");
    assert!(check(&dialog, "Ben Example").is_active());
    press("Return");
    wait_closed(&harness.window);
    let got = harness.answered(1);
    assert_eq!(got[0]["values"]["name"], "x");
    assert_eq!(got[0]["values"]["to"], json!(["ann", "ben"]));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_form_tells_of_changes_and_checks_the_chooser_paths() {
    use crate::plugins::form::{FieldForm, FormContent, Look};
    use lcmd_core::plugins::protocol::form::{FieldSpec, Form, MAX_FORM_CHOICES};

    adw::init().unwrap();
    let specs: Vec<FieldSpec> = serde_json::from_value(json!([
        {"key": "on", "type": "bool", "label": "On"},
        {"key": "port", "type": "number", "label": "Port",
         "default_when": [{"field": "on", "is": [true], "value": 2}]},
    ]))
    .unwrap();
    let form = Form::check(specs, Vec::new(), MAX_FORM_CHOICES).unwrap();
    let values = [("port".to_owned(), json!(""))].into();
    let built = FieldForm::new(&FormContent {
        look: Look::Labelled,
        plugin: "Test",
        language: "en",
        fields: &form.fields,
        groups: &form.groups,
        values: &values,
        errors: &std::collections::BTreeMap::new(),
    });
    let told: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = Rc::clone(&told);
    built.connect_changed(move |key| seen.borrow_mut().push(key.to_owned()));
    widgets::<gtk::Switch>(built.widget())[0].set_active(true);
    assert_eq!(*told.borrow(), ["on"], "not for what a default changes");
    // What was cleared stays empty.
    assert_eq!(built.values().get("port"), None);

    assert!(crate::plugins::form::chosen(&lcmd_gio::file_for_uri("sftp://host/x")).is_err());
    let local = if cfg!(windows) { r"C:\tmp\x" } else { "/tmp/x" };
    assert_eq!(
        crate::plugins::form::chosen(&gio::File::for_path(local)),
        Ok(local.to_owned())
    );
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let odd = std::ffi::OsStr::from_bytes(b"/tmp/\xff");
        assert!(crate::plugins::form::chosen(&gio::File::for_path(odd)).is_err());
    }
}

/// The test runner turns portals off for this one, so that GTK's own chooser
/// opens, which can be driven.
#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
#[cfg(not(windows))]
#[allow(deprecated)]
fn the_file_chooser_fills_the_field_and_closes_with_the_form() {
    let harness = Harness::new("form-chooser");
    script(&[every_kind()]);
    let dialog = harness.open();
    let browse = widgets::<gtk::Button>(&row(&dialog, "key_file"))
        .into_iter()
        .find(|button| button.widget_name() == "plugin-form-browse")
        .unwrap();
    let chooser = || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::FileChooserDialog>().ok())
            .find(gtk::prelude::WidgetExt::is_visible)
    };
    browse.emit_clicked();
    pump_until("the chooser", || chooser().is_some());
    // The tooltip would be on top of the chooser.
    assert!(!browse.has_tooltip());
    let shown = chooser().unwrap();
    assert_eq!(shown.title().unwrap(), "Choose a file");
    let file = gio::File::for_path(harness.directory.join("work/a.txt"));
    gtk::prelude::FileChooserExt::set_file(&shown, &file).unwrap();
    pump(Duration::from_millis(800));
    gtk::prelude::DialogExt::response(&shown, gtk::ResponseType::Accept);
    pump_until("the path", || {
        entry(&dialog, "key_file").text() == file.path().unwrap().to_str().unwrap()
    });
    assert!(browse.has_tooltip());

    browse.emit_clicked();
    pump_until("the chooser", || chooser().is_some());
    harness
        .window
        .operations()
        .cancel_plugin_commands(&[ID.to_owned()].into());
    wait_closed(&harness.window);
    pump_until("the chooser to close", || chooser().is_none());
    pump_until("the tooltip back", || browse.has_tooltip());
}

/// A label of a hostile plugin: markup, direction tricks, as long as allowed.
fn hostile(start: &str, length: usize) -> String {
    let text = format!(
        "<b>{start}</b> &amp; \u{202e}evil\u{2066} {}",
        "W".repeat(length)
    );
    text.chars().take(length).collect()
}

fn hostile_form() -> Value {
    let choices: Vec<Value> = (0..1000)
        .map(|n| json!({"value": format!("v{n}"), "label": hostile(&format!("c{n}"), 100)}))
        .collect();
    let mut fields = vec![
        json!({"key": "many", "type": "choices", "label": hostile("many", 100),
               "help": hostile("help", 300), "choices": choices}),
        json!({"key": "one", "type": "choice", "label": hostile("one", 100), "choices": choices}),
        json!({"key": "secret", "type": "secret", "label": hostile("secret", 100)}),
    ];
    for n in 0..29 {
        let kind = ["text", "number", "bool"][n % 3];
        fields.push(json!({"key": format!("f{n}"), "type": kind,
            "label": hostile(&format!("f{n}"), 100), "help": hostile("help", 300)}));
    }
    json!({"key": "hostile", "text": hostile("text", 2000), "ok": hostile("ok", 30),
           "fields": fields,
           "errors": {"f0": hostile("error", 300)}})
}

/// What is wider than the dialog.
fn too_wide(dialog: &adw::Dialog, window: &LcmdWindow, width: i32) -> Vec<String> {
    let content = dialog.child().unwrap();
    let mut problems = Vec::new();
    let minimum = content.measure(gtk::Orientation::Horizontal, -1).0;
    if minimum > width || content.width() > width {
        problems.push(format!("needs {minimum} px, is {} px", content.width()));
    }
    let right = f64::from(window.width()) + 0.5;
    for widget in widgets::<gtk::Widget>(&content) {
        let control = widget.is::<gtk::Button>()
            || widget.is::<gtk::Entry>()
            || widget.is::<gtk::DropDown>()
            || widget.is::<gtk::Switch>()
            || widget.is::<gtk::Label>();
        if control
            && widget.is_mapped()
            && let Some(rect) = widget.compute_bounds(window)
            && (rect.x() < 0.0 || f64::from(rect.x() + rect.width()) > right)
        {
            problems.push(format!("{} at {rect:?}", widget.type_().name()));
        }
    }
    problems
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_hostile_form_stays_plain_text_inside_a_narrow_window() {
    let harness = Harness::sized("form-hostile", 360, 700);
    script(&[hostile_form()]);
    let started = Instant::now();
    let dialog = harness.open();
    let taken = started.elapsed();
    assert!(taken < Duration::from_secs(8), "{taken:?}");
    let shown = labels(&dialog);
    assert!(
        shown
            .iter()
            .any(|label| label.starts_with("<b>f0</b> &amp; evil"))
    );
    assert!(
        !shown
            .iter()
            .any(|label| label.contains(['\u{202e}', '\u{2066}'])),
        "no direction marks"
    );
    assert!(shown.iter().any(|label| label == "Plugin “Forms”"));
    // A thousand choices make only the rows in view.
    let rows = widgets::<gtk::CheckButton>(&row(&dialog, "many")).len();
    assert!(rows > 0 && rows < 250, "{rows}");
    assert_eq!(
        too_wide(&dialog, &harness.window, 360),
        Vec::<String>::new()
    );
    shot(&harness.window, "form-hostile-narrow");

    let search: gtk::SearchEntry = part(&dialog, "many");
    search.set_text("c999");
    let found = || {
        let shown: Vec<gtk::CheckButton> = widgets::<gtk::CheckButton>(&row(&dialog, "many"))
            .into_iter()
            .filter(gtk::prelude::WidgetExt::is_mapped)
            .collect();
        match shown.as_slice() {
            [only]
                if widgets::<gtk::Label>(only)[0]
                    .text()
                    .starts_with("<b>c999</b>") =>
            {
                Some(only.clone())
            }
            _ => None,
        }
    };
    pump_until("the found one", || found().is_some());
    found().unwrap().set_active(true);
    search.set_text("");
    accept(&dialog);
    wait_closed(&harness.window);
    assert_eq!(harness.answered(1)[0]["values"]["many"], json!(["v999"]));
}

/// A form with texts as long as German ones.
fn long_form() -> Value {
    json!({
        "key": "long", "ok": "Verschlüsselung durchführen",
        "text": "Drei ausgewählte Bilddateien aus dem Ordner „Urlaubsfotografien“",
        "fields": [
            {"key": "a", "type": "text", "browse": "folder",
             "label": "Speicherort für die verkleinerten Bilddateien",
             "help": "Der Ordner wird angelegt, falls er noch nicht vorhanden ist."},
            {"key": "b", "type": "choice",
             "label": "Zu verwendende Verschlüsselungsgeschwindigkeit",
             "choices": [{"value": "x", "label": "Unverändert wie bei der Ausgangsdatei"}]},
            {"key": "c", "type": "bool",
             "label": "Aufnahmedatum und Kameraeinstellungen beibehalten"},
            {"key": "d", "type": "secret", "label": "Verschlüsselungskennwortsatz"},
        ],
        "errors": {"a": "In diesen Ordner kann nicht geschrieben werden."}})
}

/// Scrolls the form to its end, with the folded fields open.
fn to_the_end(dialog: &adw::Dialog) {
    for expander in widgets::<adw::ExpanderRow>(dialog) {
        expander.set_expanded(true);
    }
    pump(Duration::from_millis(800));
    let scroller = widgets::<gtk::ScrolledWindow>(dialog).remove(0);
    let adjustment = scroller.vadjustment();
    adjustment.set_value(adjustment.upper());
}

/// Pictures to look at.
#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn pictures_of_the_form_light_dark_and_narrow() {
    let harness = Harness::new("form-pictures");
    for (scheme, mode) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        for (name, form) in [("form", every_kind()), ("form-long", long_form())] {
            script(&[form]);
            let dialog = harness.open();
            shot(&harness.window, &format!("{name}-{mode}"));
            to_the_end(&dialog);
            shot(&harness.window, &format!("{name}-{mode}-end"));
            button(&dialog, "plugin-form-cancel").emit_clicked();
            wait_closed(&harness.window);
            pump_until("no job", || harness.jobs() == 0);
        }
    }
    let narrow = Harness::window(&harness.app, &harness.directory, 360, 640);
    for (scheme, mode) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        for (name, form) in [("form", every_kind()), ("form-long", long_form())] {
            script(&[form]);
            run_command(&narrow);
            let dialog = wait_form(&narrow);
            assert_eq!(
                too_wide(&dialog, &narrow, 360),
                Vec::<String>::new(),
                "{name}"
            );
            shot(&narrow, &format!("{name}-narrow-{mode}"));
            button(&dialog, "plugin-form-cancel").emit_clicked();
            wait_closed(&narrow);
            pump_until("no job", || harness.jobs() == 0);
        }
    }
}

#[path = "settings_page_tests.rs"]
mod settings_page_tests;

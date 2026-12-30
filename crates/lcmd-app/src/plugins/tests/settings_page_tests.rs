//! GUI tests of the settings page of a plugin and of removing what is saved for
//! plugins, with the plugin "Forms" of the tests around them.

use lcmd_core::network::Secret;

use super::*;
use crate::a11y::a11y_audit;
use crate::dialogs::question_dialog::QuestionDialog;
use crate::tests::tab_stops::tab_stops;

const SECRET: &str = "zażółć-s3cret of a setting";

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

fn dialog(window: &LcmdWindow, name: &str) -> Option<adw::Dialog> {
    let dialogs = window.dialogs();
    (0..dialogs.n_items())
        .filter_map(|index| dialogs.item(index).and_downcast::<adw::Dialog>())
        .find(|dialog| dialog.widget_name() == name)
}

#[track_caller]
fn wait_dialog(window: &LcmdWindow, name: &str) -> adw::Dialog {
    pump_until(name, || dialog(window, name).is_some());
    pump(Duration::from_millis(400));
    dialog(window, name).unwrap()
}

/// The widget of type `T` of the field `key`.
#[track_caller]
fn field<T: IsA<gtk::Widget>>(page: &adw::Dialog, key: &str) -> T {
    let row = widgets::<adw::PreferencesRow>(page)
        .into_iter()
        .find(|row| row.widget_name() == format!("plugin-field-{key}"))
        .unwrap_or_else(|| panic!("no field {key}"));
    widgets::<T>(&row)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no widget in {key}"))
}

fn says(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    widgets::<gtk::Label>(root)
        .iter()
        .any(|label| label.is_visible() && label.text().contains(text))
}

fn button(root: &impl IsA<gtk::Widget>, label: &str) -> gtk::Button {
    widgets::<gtk::Button>(root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("no button {label}"))
}

fn button_row(root: &impl IsA<gtk::Widget>, title: &str) -> adw::ButtonRow {
    widgets::<adw::ButtonRow>(root)
        .into_iter()
        .find(|row| row.title() == title)
        .unwrap_or_else(|| panic!("no row {title}"))
}

fn activate(row: &adw::ButtonRow) {
    row.emit_by_name::<()>("activated", &[]);
    pump(Duration::from_millis(300));
}

/// Opens Preferences > Plugins and the settings page of the plugin.
fn open_page(window: &LcmdWindow) -> (Box<dyn Fn()>, adw::Dialog) {
    let (close, root) = crate::settings::test_open_page(window, "plugins");
    pump(Duration::from_millis(500));
    activate(&button_row(&root, "Settings…"));
    (close, wait_dialog(window, "plugin-settings"))
}

/// The saved setting `key`, in either file.
fn saved(window: &LcmdWindow, key: &str) -> Option<String> {
    let config = window.config_snapshot();
    let fields = lcmd_core::plugins::find_plugins(&standard_folders())
        .into_iter()
        .find(|plugin| plugin.id == ID)
        .unwrap()
        .manifest
        .unwrap()
        .settings
        .fields;
    config
        .plugin_values(ID, &fields)
        .get(key)
        .map(ToString::to_string)
}

fn assert_not_written(folder: &std::path::Path) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            assert_not_written(&path);
        } else {
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                !bytes
                    .windows(SECRET.len())
                    .any(|window| window == SECRET.as_bytes()),
                "the password is in {}",
                path.display()
            );
        }
    }
}

/// The parameters the command got and what it was answered for `steps`.
fn run_and_get(harness: &Harness, steps: &Value) -> Value {
    let got = plugin_folder().join("got.jsonl");
    let _ = std::fs::remove_file(&got);
    write_script(&json!({"command.run": {"steps": steps}}));
    run_command(&harness.window);
    pump_until("the command ran", || {
        std::fs::read_to_string(&got).is_ok_and(|text| text.ends_with('\n'))
    });
    pump_until("no job", || harness.jobs() == 0);
    serde_json::from_str(
        std::fs::read_to_string(&got)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap()
}

fn running() -> bool {
    crate::plugins::test_host().is_some_and(|host| host.status(ID).running)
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
            .save_to_png(std::path::Path::new(&dir).join(format!("{name}-{suffix}.png")))
            .expect("PNG");
    }
    style.set_color_scheme(adw::ColorScheme::Default);
}

fn harness(name: &str) -> Harness {
    crate::network::credentials::disable_keyring();
    Harness::new(name)
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_change_counts_at_once_and_the_plugin_gets_it() {
    let harness = harness("settings-change");
    let window = &harness.window;
    let (_close, page) = open_page(window);
    assert!(!running(), "the page starts no plugin");
    screenshot(window, "plugin-settings");
    let limit: gtk::Entry = field(&page, "limit");
    assert_eq!(limit.text(), "5");
    assert_eq!(saved(window, "limit"), None);

    limit.set_text("9");
    assert_eq!(saved(window, "limit"), None, "not on each letter");
    pump_until("saved", || saved(window, "limit").as_deref() == Some("9"));

    limit.set_text("many");
    pump_until("refused", || says(&page, "“Limit” is not valid."));
    screenshot(window, "plugin-settings-error");
    assert_eq!(saved(window, "limit").as_deref(), Some("9"));

    // A path is of this computer; leaving the field saves it at once.
    let folder: gtk::Entry = field(&page, "folder");
    folder.grab_focus();
    folder.set_text("/tmp/kept");
    limit.grab_focus();
    pump(Duration::from_millis(100));
    let config = window.config_snapshot();
    assert_eq!(
        config.plugin_settings_here.plugins().collect::<Vec<_>>(),
        [ID]
    );
    assert_eq!(saved(window, "folder").as_deref(), Some("\"/tmp/kept\""));
    assert!(!running());

    let got = run_and_get(&harness, &json!([]));
    assert_eq!(got["params"]["settings"]["limit"], 9);
    assert_eq!(got["params"]["settings"]["folder"], "/tmp/kept");

    // The default is not written.
    limit.set_text("5");
    pump_until("default", || saved(window, "limit").is_none());
    assert!(!says(&page, "“Limit” is not valid."));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn reset_takes_the_settings_and_undo_brings_them_back() {
    let harness = harness("settings-reset");
    let window = &harness.window;
    let (_close, page) = open_page(window);
    let limit: gtk::Entry = field(&page, "limit");
    limit.set_text("9");
    pump_until("saved", || saved(window, "limit").is_some());

    button(&page, "Reset to defaults").emit_clicked();
    pump(Duration::from_millis(300));
    assert_eq!(saved(window, "limit"), None);
    assert_eq!(limit.text(), "5");
    button(&page, "Undo").emit_clicked();
    pump(Duration::from_millis(300));
    assert_eq!(saved(window, "limit").as_deref(), Some("9"));
    assert_eq!(limit.text(), "9");

    // Closing saves what was typed; a change made elsewhere shows.
    limit.set_text("11");
    page.close();
    pump(Duration::from_millis(300));
    assert_eq!(saved(window, "limit").as_deref(), Some("11"));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_page_follows_a_change_made_elsewhere() {
    let harness = harness("settings-elsewhere");
    let window = &harness.window;
    let (_close, page) = open_page(window);
    let limit: gtk::Entry = field(&page, "limit");
    let mut table = toml::Table::new();
    table.insert(
        ID.to_owned(),
        toml::Value::Table(
            [("limit".to_owned(), toml::Value::Integer(7))]
                .into_iter()
                .collect(),
        ),
    );
    window
        .save_config_setting("plugin_settings", &table)
        .unwrap();
    pump_until("shown", || limit.text() == "7");
    // A value that does not fit is kept, and the default shows.
    let mut table = toml::Table::new();
    table.insert(
        ID.to_owned(),
        toml::Value::Table(
            [("limit".to_owned(), toml::Value::String("lots".into()))]
                .into_iter()
                .collect(),
        ),
    );
    window
        .save_config_setting("plugin_settings", &table)
        .unwrap();
    pump_until("the default", || limit.text() == "5");
    assert_eq!(saved(window, "limit").as_deref(), Some("\"lots\""));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_password_of_a_setting_is_saved_replaced_and_removed() {
    let harness = harness("settings-password");
    let window = &harness.window;
    let (_close, page) = open_page(window);
    assert!(says(&page, "No password is saved."));
    assert!(says(&page, "Sent to the plugin “Forms”."));
    let secret: gtk::PasswordEntry = field(&page, "api_key");
    secret.set_text(SECRET);
    pump(Duration::from_millis(1200));
    assert!(says(&page, "No password is saved."), "not while typing");
    crate::a11y::take_announcements();
    secret.emit_activate();
    // No keyring takes it here. Where there could be one, the page says so, also
    // after it has followed the change of the settings.
    let said = if lcmd_gio::keyring::possible() {
        "the keyring did not take it"
    } else {
        "A password is saved."
    };
    pump_until("saved", || says(&page, said));
    pump(Duration::from_millis(800));
    assert!(says(&page, said), "still said");
    // The change is said once.
    let announced = crate::a11y::take_announcements();
    let of_password: Vec<_> = announced
        .iter()
        .filter(|text| text.contains("password"))
        .collect();
    assert!(
        matches!(of_password[..], [text] if text.contains(said)),
        "{announced:?}"
    );
    assert_eq!(secret.text(), "");
    assert_not_written(&harness.directory.join("config"));
    screenshot(window, "plugin-settings-password");

    let got = run_and_get(
        &harness,
        &json!([{"method": "password", "params": {"setting": "api_key"}}]),
    );
    assert_eq!(got["answers"][0]["password"], SECRET);
    assert!(!got["params"]["settings"].to_string().contains(SECRET));

    button(&page, "Remove password").emit_clicked();
    pump_until("removed", || says(&page, "No password is saved."));
    let announced = crate::a11y::take_announcements();
    assert!(
        announced.iter().any(|text| text == "No password is saved."),
        "{announced:?}"
    );
    let got = run_and_get(
        &harness,
        &json!([{"method": "password", "params": {"setting": "api_key"}}]),
    );
    assert_eq!(got["answers"][0]["error"], "password_required");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_page_says_when_passwords_are_not_saved() {
    let harness = harness("settings-never");
    let window = &harness.window;
    window
        .save_config_setting("network.credential_storage", &"never")
        .unwrap();
    let (_close, page) = open_page(window);
    pump_until("said", || says(&page, "Passwords are not saved"));
    let secret: gtk::PasswordEntry = field(&page, "api_key");
    assert!(!secret.is_sensitive());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_plugin_that_is_off_has_its_page_and_the_search_finds_it() {
    let harness = harness("settings-off");
    let window = &harness.window;
    let mut plugins = window.config_snapshot().plugins;
    plugins.turn_off(ID);
    window
        .save_config_setting("plugins.trusted", &plugins.trusted)
        .unwrap();
    let (close, root) = crate::settings::test_open_page(window, "plugins");
    pump(Duration::from_millis(500));
    let row = button_row(&root, "Settings…");
    let expander = row
        .ancestor(adw::ExpanderRow::static_type())
        .and_downcast::<adw::ExpanderRow>()
        .unwrap();
    let search = widgets::<gtk::SearchEntry>(window)
        .into_iter()
        .find(gtk::prelude::WidgetExt::is_mapped)
        .unwrap();
    for (query, found) in [("limit", true), ("no such thing", false), ("Forms", true)] {
        search.set_text(query);
        pump(Duration::from_millis(600));
        assert_eq!(expander.is_visible(), found, "{query}");
    }
    search.set_text("");
    pump(Duration::from_millis(600));
    activate(&row);
    let page = wait_dialog(window, "plugin-settings");
    field::<gtk::Entry>(&page, "limit").set_text("3");
    pump_until("saved", || saved(window, "limit").as_deref() == Some("3"));
    assert!(!running());
    page.close();
    close();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_saved_settings_of_a_plugin_that_is_gone_are_listed_and_removed() {
    let harness = harness("settings-gone");
    let window = &harness.window;
    let (close, root) = crate::settings::test_open_page(window, "plugins");
    pump(Duration::from_millis(500));
    let row = button_row(&root, "Remove saved settings…");
    assert!(!row.is_sensitive(), "nothing is saved");
    let mut table = toml::Table::new();
    table.insert(
        "gone.plugin".to_owned(),
        toml::Value::Table(
            [("limit".to_owned(), toml::Value::Integer(7))]
                .into_iter()
                .collect(),
        ),
    );
    window
        .save_config_setting("plugin_settings", &table)
        .unwrap();
    glib::MainContext::default()
        .block_on(crate::network::credentials::settings::save(
            window,
            "gone.plugin",
            "key",
            "Gone",
            Secret::new(SECRET),
        ))
        .unwrap();
    pump(Duration::from_millis(300));
    assert!(row.is_sensitive());
    activate(&row);
    let list = wait_dialog(window, "plugin-saved-settings");
    let entry = widgets::<adw::ActionRow>(&list).remove(0);
    assert_eq!(entry.title(), "gone.plugin");
    assert_eq!(
        entry.subtitle().as_deref(),
        Some("Settings · Passwords · Plugin not installed")
    );
    screenshot(window, "plugin-saved-settings");
    let remove = || {
        widgets::<gtk::Button>(&entry)
            .into_iter()
            .find(|button| button.tooltip_text().is_some())
            .unwrap()
            .emit_clicked();
        pump(Duration::from_millis(400));
        wait_dialog(window, "plugin-remove-saved-question")
            .downcast::<QuestionDialog>()
            .unwrap()
    };
    remove().respond("cancel");
    pump(Duration::from_millis(400));
    assert!(!window.config_snapshot().saved_for_plugins().is_empty());
    remove().respond("remove");
    pump_until("removed", || {
        window.config_snapshot().saved_for_plugins().is_empty()
    });
    pump_until("closed", || {
        dialog(window, "plugin-saved-settings").is_none()
    });
    assert!(!row.is_sensitive());
    close();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a11y_audit_plugin_settings_page() {
    assert!(a11y_audit::backend_available());
    let harness = harness("settings-a11y");
    let window = &harness.window;
    let (_close, page) = open_page(window);
    let audit = |dialog: &adw::Dialog| {
        let mut findings = a11y_audit::audit_tree(dialog.upcast_ref());
        findings.extend(a11y_audit::audit_keyboard_access(dialog.upcast_ref()));
        assert_eq!(findings, Vec::<String>::new());
    };
    audit(&page);
    field::<gtk::Entry>(&page, "limit").set_text("many");
    field::<gtk::PasswordEntry>(&page, "api_key").set_text(SECRET);
    field::<gtk::PasswordEntry>(&page, "api_key").emit_activate();
    pump_until("both", || {
        says(&page, "is not valid") && says(&page, "A password is saved")
    });
    audit(&page);
    page.close();
    pump(Duration::from_millis(400));
    crate::tests::test_input::resize_shown_window(window, 360, 720);
    pump_until("a narrow window", || window.width() <= 360);
    activate(&button_row(window, "Settings…"));
    let page = wait_dialog(window, "plugin-settings");
    screenshot(window, "plugin-settings-narrow");
    assert!(window.width() <= 360, "nothing widened the window");
    audit(&page);
}

static MESSAGES: std::sync::OnceLock<std::collections::HashMap<String, String>> =
    std::sync::OnceLock::new();

fn find(message: &str) -> String {
    let found = MESSAGES.get().and_then(|messages| messages.get(message));
    found.map_or_else(|| message.to_owned(), Clone::clone)
}

/// Makes the messages German, from the catalog itself, for pictures of the
/// longer texts: the tests run without compiled catalogs in the environment.
fn german() {
    fn unquote(line: &str) -> String {
        let inner = &line[1..line.len() - 1];
        inner.replace("\\\"", "\"").replace("\\n", "\n")
    }
    MESSAGES.get_or_init(|| {
        let mut messages = std::collections::HashMap::new();
        for block in include_str!("../../../../../po/de.po").split("\n\n") {
            let (mut id, mut text, mut into) = (String::new(), String::new(), 0);
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("msgid ") {
                    (into, id) = (1, unquote(rest));
                } else if let Some(rest) = line.strip_prefix("msgstr ") {
                    (into, text) = (2, unquote(rest));
                } else if line.starts_with('"') && into == 1 {
                    id.push_str(&unquote(line));
                } else if line.starts_with('"') && into == 2 {
                    text.push_str(&unquote(line));
                }
            }
            if !text.is_empty() {
                messages.insert(id, text);
            }
        }
        messages
    });
    lcmd_core::i18n::set_translator(lcmd_core::i18n::Translator {
        gettext: find,
        pgettext: |_, message| find(message),
        ngettext: |one, _, _| find(one),
        npgettext: |_, one, _, _| find(one),
    });
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_page_and_the_saved_settings_fit_a_narrow_window_in_german() {
    german();
    let harness = harness("settings-german");
    let window = &harness.window;
    crate::tests::test_input::resize_shown_window(window, 360, 720);
    pump_until("a narrow window", || window.width() <= 360);
    let (_close, root) = crate::settings::test_open_page(window, "plugins");
    pump(Duration::from_millis(500));
    activate(&button_row(&root, "Einstellungen…"));
    let page = wait_dialog(window, "plugin-settings");
    let secret: gtk::PasswordEntry = field(&page, "api_key");
    secret.set_text(SECRET);
    secret.emit_activate();
    let said = if lcmd_gio::keyring::possible() {
        "Ein Passwort ist verschlüsselt"
    } else {
        "Ein Passwort ist gespeichert."
    };
    pump_until("saved", || says(&page, said));
    screenshot(window, "plugin-settings-narrow-german");
    assert!(window.width() <= 360, "nothing widened the window");
    page.close();
    pump(Duration::from_millis(400));
    activate(&button_row(&root, "Gespeicherte Einstellungen entfernen…"));
    wait_dialog(window, "plugin-saved-settings");
    screenshot(window, "plugin-saved-settings-narrow-german");
    assert!(window.width() <= 360, "nothing widened the window");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn tab_reaches_the_settings_with_the_password_switched_off() {
    let harness = harness("settings-tab");
    let window = &harness.window;
    window
        .save_config_setting(
            "network.credential_storage",
            &lcmd_core::network::CredentialStorage::Never,
        )
        .unwrap();
    let (_close, page) = open_page(window);
    pump_until("said", || says(&page, "Passwords are not saved"));
    let limit: gtk::Entry = field(&page, "limit");
    let folder: gtk::Entry = field(&page, "folder");
    for direction in [
        gtk::DirectionType::TabForward,
        gtk::DirectionType::TabBackward,
    ] {
        let stops = tab_stops(&limit, direction);
        for entry in [&limit, &folder] {
            assert!(
                stops.iter().any(|stop| stop.is_ancestor(entry)),
                "{direction:?}: Tab went past a setting: {stops:?}"
            );
        }
    }
}

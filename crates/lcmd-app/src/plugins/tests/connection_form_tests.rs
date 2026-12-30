//! GUI tests of the connection form with the richer fields of a plugin: several
//! passwords, fields that depend on others, the field a plugin blames and
//! settings of another version of the plugin. With the plugin "Forms" of
//! `forms_tests`.

use super::super::forms_tests::{ID as FORMS, turn_on};
use super::*;
use crate::tests::tab_stops::tab_stops;

const PROXY_PASSWORD: &str = "zażółć-s3cret-of-the-proxy";

fn forms_folder() -> PathBuf {
    standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path
        .join(FORMS)
}

/// Installs and turns on "Forms" next to the plugin already running.
fn add_forms(window: &LcmdWindow) {
    turn_on(window);
    crate::plugins::rescan(&window.config_snapshot().plugins);
    pump(Duration::from_millis(300));
}

/// What the plugin does when it is connected to.
fn on_connect(script: &serde_json::Value) {
    let script = serde_json::json!({"filesystem.connect": script});
    std::fs::write(forms_folder().join("script.json"), script.to_string()).unwrap();
    let _ = std::fs::remove_file(forms_folder().join("got.jsonl"));
}

/// What the plugin was answered when it was connected to.
fn connect_answers(window: &LcmdWindow, location: &NetworkLocation) -> serde_json::Value {
    let got = forms_folder().join("got.jsonl");
    let connected = || {
        std::fs::read_to_string(&got)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|line| line["method"] == "filesystem.connect")
    };
    let _ = std::fs::remove_file(&got);
    window.dispatch(Msg::Navigate(Location::local("/")));
    pump(Duration::from_millis(300));
    crate::plugins::test_host().unwrap().stop(FORMS);
    crate::plugins::places::forget(location);
    crate::network::connect_location(window, Side::Left, location);
    pump_until("connected", || connected().is_some());
    pump(Duration::from_millis(500));
    connected().unwrap()["answers"].clone()
}

fn edit(window: &LcmdWindow, location: NetworkLocation) -> Rc<EditForm> {
    net_locations::open(window);
    pump(Duration::from_millis(300));
    let manager = net_locations::current().unwrap();
    EditForm::open(&manager, Some(location));
    pump(Duration::from_millis(500));
    manager.form.borrow().clone().unwrap()
}

fn close(form: &EditForm) {
    form.dialog.close();
    if let Some(manager) = net_locations::current() {
        manager.dialog.close();
    }
    pump(Duration::from_millis(500));
}

/// Whether a row of the form with `title` is shown.
fn has_row(form: &EditForm, title: &str) -> bool {
    widgets::<adw::PreferencesRow>(&form.dialog)
        .iter()
        .any(|row| row.title() == title && row.is_visible())
}

/// How many notes say that the plugin gets what is typed: one for each group
/// with a password field.
fn notes(form: &EditForm) -> usize {
    widgets::<adw::PreferencesRow>(&form.dialog)
        .iter()
        .filter(|row| row.widget_name() == "plugin-password-note" && row.is_visible())
        .filter(|row| shows(*row, "Sent to the plugin “Forms”."))
        .count()
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
#[allow(clippy::too_many_lines)]
fn a_connection_keeps_several_passwords_and_hidden_fields() {
    let harness = Harness::new("places-rich", true);
    let window = harness.window();
    add_forms(&window);
    let form = add_form(&window, "Mail (Forms)");
    assert_eq!(row_titled::<adw::EntryRow>(&form, "Port").text(), "993");
    assert!(!has_row(&form, "Proxy") && !has_row(&form, "Password of the proxy"));
    assert!(
        !widgets::<adw::PasswordEntryRow>(&form.dialog)
            .iter()
            .any(gtk::prelude::WidgetExt::is_visible),
        "asked every time"
    );
    assert_eq!(notes(&form), 0);

    form.name.set_text("Post");
    set(&form, "Server", "mail.example.org");
    let proxy = row_titled::<adw::SwitchRow>(&form, "Use a proxy");
    proxy.set_active(true);
    pump(Duration::from_millis(200));
    set(&form, "Proxy", "proxy.example.org");
    // What is typed stays while the field is hidden.
    proxy.set_active(false);
    pump(Duration::from_millis(200));
    assert!(!has_row(&form, "Proxy"));
    proxy.set_active(true);
    pump(Duration::from_millis(200));
    assert_eq!(
        row_titled::<adw::EntryRow>(&form, "Proxy").text(),
        "proxy.example.org"
    );
    form.plugin_form().unwrap().mode.set_selected(1);
    pump(Duration::from_millis(200));
    row_titled::<adw::PasswordEntryRow>(&form, "Password").set_text(PASSWORD);
    row_titled::<adw::PasswordEntryRow>(&form, "Password of the proxy").set_text(PROXY_PASSWORD);
    assert_eq!(notes(&form), 1);
    screenshot(&window, "places-rich-form");
    submit(&form);
    pump_until("saved", || harness.saved().len() == 1);
    pump(Duration::from_millis(500));
    keep_in_settings(&window);
    let saved = harness.saved().remove(0);
    assert_eq!(saved.credential, CredentialMode::Stored);
    assert!(saved.has_own_password());
    assert_eq!(saved.keyed_passwords.len(), 1);
    assert_eq!(saved.settings["port"].as_integer(), Some(993));
    assert_eq!(
        saved.settings["proxy_host"].as_str(),
        Some("proxy.example.org")
    );
    assert!(!saved.settings.contains_key("password"));
    assert!(!saved.settings.contains_key("proxy_password"));
    harness.assert_password_not_written();
    net_locations::current().unwrap().dialog.close();
    pump(Duration::from_millis(500));

    // The plugin gets each without a question.
    on_connect(&serde_json::json!({"steps": [
        {"method": "password", "params": {}},
        {"method": "password", "params": {"field": "proxy_password"}},
    ]}));
    assert_eq!(
        connect_answers(&window, &saved),
        serde_json::json!([{"password": PASSWORD}, {"password": PROXY_PASSWORD}])
    );
    assert_eq!(window.dialogs().n_items(), 0);

    // Another port is another server for what the plugin asked for by itself,
    // not for the fields of the form; a hidden field keeps its value.
    let form = edit(&window, saved);
    assert!(has_row(&form, "New password (empty keeps the saved one)"));
    assert!(has_row(
        &form,
        "Password of the proxy (empty keeps the saved one)"
    ));
    set(&form, "Port", "143");
    row_titled::<adw::SwitchRow>(&form, "Use a proxy").set_active(false);
    pump(Duration::from_millis(200));
    assert_eq!(notes(&form), 1);
    submit(&form);
    pump(Duration::from_millis(800));
    let saved = harness.saved().remove(0);
    assert_eq!(saved.settings["port"].as_integer(), Some(143));
    assert_eq!(
        saved.settings["proxy_host"].as_str(),
        Some("proxy.example.org")
    );
    assert!(saved.has_own_password());
    assert_eq!(saved.keyed_passwords.len(), 1);
    close(&form);

    // "Ask every time" removes all of them.
    let form = edit(&window, saved);
    form.plugin_form().unwrap().mode.set_selected(0);
    submit(&form);
    pump_until("removed", || !harness.saved()[0].has_saved_password());
    assert!(harness.saved()[0].keyed_passwords.is_empty());
    harness.assert_password_not_written();
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_field_a_plugin_blames_is_marked_when_the_location_is_edited() {
    let harness = Harness::new("places-fault", true);
    let window = harness.window();
    add_forms(&window);
    let form = add_form(&window, "Mail (Forms)");
    form.name.set_text("Post");
    set(&form, "Server", "mail.example.org");
    submit(&form);
    pump_until("saved", || harness.saved().len() == 1);
    close(&form);
    let saved = harness.saved().remove(0);
    on_connect(&serde_json::json!({"error":
        {"code": "unavailable", "message": "No server has this name.", "field": "server"}}));
    connect_answers(&window, &saved);
    pump_until("failed", || {
        crate::plugins::places::fault(&saved.id).is_some()
    });
    let form = edit(&window, saved);
    let server = row_titled::<adw::EntryRow>(&form, "Server");
    assert!(server.has_css_class("error"));
    assert!(form.error.is_visible());
    assert!(form.error.text().contains("No server has this name."));
    screenshot(&window, "places-rich-fault");
    server.set_text("imap.example.org");
    pump(Duration::from_millis(200));
    assert!(!server.has_css_class("error") && !form.error.is_visible());
    submit(&form);
    pump(Duration::from_millis(500));
    close(&form);
    // Nothing is known of the changed settings.
    let form = edit(&window, harness.saved().remove(0));
    assert!(!row_titled::<adw::EntryRow>(&form, "Server").has_css_class("error"));
    assert!(!form.error.is_visible());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn editing_keeps_what_another_version_of_the_plugin_saved() {
    let harness = Harness::new("places-newer", true);
    harness.save("Work", &[("security", "starttls"), ("newer", "kept")]);
    let window = harness.window();
    let form = edit(&window, harness.saved().remove(0));
    // A field the saved location lacks has its default.
    assert_eq!(row_titled::<adw::EntryRow>(&form, "Port").text(), "22");
    let security = row_titled::<adw::ComboRow>(&form, "Security");
    assert_eq!(
        security
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .map(|item| item.string().to_string()),
        Some("starttls".to_owned())
    );
    form.name.set_text("Works");
    submit(&form);
    pump(Duration::from_millis(500));
    let saved = harness.saved().remove(0);
    assert_eq!(saved.name, "Works");
    assert_eq!(saved.settings["security"].as_str(), Some("starttls"));
    assert_eq!(saved.settings["newer"].as_str(), Some("kept"));
    assert_eq!(saved.settings["port"].as_integer(), Some(22));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn an_open_folder_is_listed_again_when_the_settings_change() {
    let harness = Harness::new("places-reread", true);
    let manifest = standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path
        .join(ID)
        .join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let settings =
        "[settings]\n[[settings.fields]]\nkey = \"n\"\ntype = \"number\"\nlabel = \"N\"\n";
    std::fs::write(&manifest, format!("{text}\n{settings}")).unwrap();
    let log = harness.directory.join("log");
    let location = harness.save("Work", &[("log", &log.display().to_string())]);
    let window = harness.window();
    crate::network::connect_location(&window, Side::Left, &location);
    wait_listed(&window, Side::Left, &place("", &location), "hello.txt");
    pump(Duration::from_millis(500));
    let listed = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with("+list "))
            .count()
    };
    let before = listed();
    let table: toml::Table = toml::from_str(&format!("[\"{ID}\"]\nn = 2")).unwrap();
    window
        .save_config_setting("plugin_settings", &table)
        .unwrap();
    pump_until("listed again", || listed() > before);
}

/// Adds to the file system "Mail" a field after the passwords and a folded group
/// with a password and a field after it.
fn add_later_fields(window: &LcmdWindow) {
    add_forms(window);
    let path = forms_folder().join("plugin.toml");
    let manifest = std::fs::read_to_string(&path).unwrap();
    let later = r#"[[provides.fields]]
key = "folder"
type = "text"
label = "Folder"
[[provides.fields]]
key = "passphrase"
type = "secret"
label = "Passphrase"
help = "Of the key."
group = "more"
[[provides.fields]]
key = "after"
type = "text"
label = "After"
group = "more"
[[provides.groups]]
id = "more"
label = "Advanced"
advanced = true
[[provides]]
kind = "filesystem"
scheme = "news""#;
    let marker = "[[provides]]\nkind = \"filesystem\"\nscheme = \"news\"";
    assert!(manifest.contains(marker), "{manifest}");
    std::fs::write(&path, manifest.replace(marker, later)).unwrap();
    let found = lcmd_core::plugins::find_plugins(&standard_folders())
        .into_iter()
        .find(|plugin| plugin.id == FORMS)
        .unwrap();
    let mut plugins = window.config_snapshot().plugins;
    plugins.turn_on(&found);
    window
        .save_config_setting("plugins.trusted", &plugins.trusted)
        .unwrap();
    crate::plugins::apply(&plugins);
    crate::plugins::rescan(&plugins);
    pump(Duration::from_millis(300));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn tab_reaches_every_field_after_a_password() {
    let harness = Harness::new("places-tab", true);
    let window = harness.window();
    add_later_fields(&window);
    let form = add_form(&window, "Mail (Forms)");
    set(&form, "Server", "mail.example.org");
    row_titled::<adw::SwitchRow>(&form, "Use a proxy").set_active(true);
    pump(Duration::from_millis(200));
    form.plugin_form().unwrap().mode.set_selected(1);
    pump(Duration::from_millis(200));
    screenshot(&window, "places-tab-form");
    let expander = row_titled::<adw::ExpanderRow>(&form, "Advanced");
    for open in [false, true] {
        expander.set_expanded(open);
        pump(Duration::from_millis(800));
        let mut wanted: Vec<gtk::Widget> = Vec::new();
        for title in ["Server", "Proxy", "Folder"] {
            wanted.push(row_titled::<adw::EntryRow>(&form, title).upcast());
        }
        for title in ["Password", "Password of the proxy"] {
            wanted.push(row_titled::<adw::PasswordEntryRow>(&form, title).upcast());
        }
        wanted.push(expander.clone().upcast());
        if open {
            wanted.push(row_titled::<adw::PasswordEntryRow>(&form, "Passphrase").upcast());
            wanted.push(row_titled::<adw::EntryRow>(&form, "After").upcast());
        }
        for direction in [
            gtk::DirectionType::TabForward,
            gtk::DirectionType::TabBackward,
        ] {
            let stops = tab_stops(&form.name, direction);
            for field in &wanted {
                assert!(
                    stops
                        .iter()
                        .any(|stop| stop == field || stop.is_ancestor(field)),
                    "{direction:?}, open {open}: Tab went past {:?}",
                    field
                        .downcast_ref::<adw::PreferencesRow>()
                        .map(adw::prelude::PreferencesRowExt::title)
                );
            }
        }
    }
    // Down to the note, below the passwords.
    for scroller in widgets::<gtk::ScrolledWindow>(&form.dialog) {
        let adjustment = scroller.vadjustment();
        adjustment.set_value(adjustment.upper());
    }
    screenshot(&window, "places-tab-form-open");
}

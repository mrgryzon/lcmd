use std::fmt::Write as _;
use std::fs;

use lcmd_plugin_host::protocol::form::{FieldSpec, Form, MAX_CHOICES};
use serde_json::json;

use super::*;
use crate::ConfigStore;

fn fields(list: &serde_json::Value) -> Vec<Field> {
    let specs: Vec<FieldSpec> = serde_json::from_value(list.clone()).unwrap();
    Form::check(specs, Vec::new(), MAX_CHOICES).unwrap().fields
}

fn notes() -> Vec<Field> {
    fields(&json!([
        {"key": "url", "type": "text", "label": "URL"},
        {"key": "count", "type": "number", "label": "Count", "min": 1, "max": 9, "default": 3},
        {"key": "folder", "type": "text", "label": "Folder", "browse": "folder"},
        {"key": "token", "type": "secret", "label": "Token"},
    ]))
}

const SETTINGS_TOML: &str = r#"version = 6

[plugin_settings]
odd = 5

[plugin_settings.notes]
url = "https://a.test"
count = "many"
gone = [1, { deep = 2.5 }]
since = 2026-01-02

[plugin_settings."Not Installed"]
x = true
"#;

const MACHINE_TOML: &str = r#"version = 6

[plugin_settings_here.notes]
folder = "/home/u/notes"
older = "kept"
"#;

fn section(directory: &std::path::Path, file: &str, key: &str) -> Option<Value> {
    let text = fs::read_to_string(directory.join(file)).ok()?;
    text.parse::<Table>().unwrap().get(key).cloned()
}

#[test]
fn what_is_unknown_or_does_not_fit_is_written_back_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path();
    fs::write(folder.join("settings.toml"), SETTINGS_TOML).unwrap();
    fs::write(folder.join("machine.toml"), MACHINE_TOML).unwrap();
    let mut store = ConfigStore::open_at(folder).unwrap();
    assert_eq!(store.diagnostic(), None);

    // Another setting changes, in the ways the app does it.
    store.set("general.show_hidden", false).unwrap();
    store.config_mut().file_ops.buffer_size_kib = 512;
    store.save().unwrap();
    let mut before: Table = SETTINGS_TOML.parse().unwrap();
    // The TOML reader hands out a date without quotes as its text, which is also what
    // a plugin gets.
    before["plugin_settings"]["notes"]["since"] = "2026-01-02".into();
    let here: Table = MACHINE_TOML.parse().unwrap();
    assert_eq!(
        section(folder, "settings.toml", "plugin_settings").as_ref(),
        before.get("plugin_settings")
    );
    assert_eq!(
        section(folder, "machine.toml", "plugin_settings_here").as_ref(),
        here.get("plugin_settings_here")
    );

    // One setting of the plugin itself: only that one.
    let mut store = ConfigStore::open_at(folder).unwrap();
    store
        .config_mut()
        .set_plugin_value("notes", &notes(), "count", Some(&json!(7)))
        .unwrap();
    store.save().unwrap();
    let mut wanted = before["plugin_settings"].clone();
    wanted["notes"]
        .as_table_mut()
        .unwrap()
        .insert("count".into(), Value::Integer(7));
    assert_eq!(
        section(folder, "settings.toml", "plugin_settings"),
        Some(wanted)
    );
    let again = ConfigStore::open_at(folder).unwrap();
    assert_eq!(again.config(), store.config());
}

#[test]
fn a_section_of_the_wrong_form_loses_nothing_else() {
    let directory = tempfile::tempdir().unwrap();
    let text = "version = 6\nplugin_settings = 5\nplugin_answers = \"x\"\n\
                plugin_passwords = [1]\n[general]\nshow_hidden = false\n";
    fs::write(directory.path().join("settings.toml"), text).unwrap();
    let mut store = ConfigStore::open_at(directory.path()).unwrap();
    assert_eq!(store.diagnostic(), None);
    assert!(!store.config().general.show_hidden);
    assert!(store.config().plugin_values("notes", &notes()).is_empty());
    assert!(store.config().saved_for_plugins().is_empty());
    assert_eq!(
        section(directory.path(), "settings.toml", "plugin_settings"),
        Some(Value::Integer(5))
    );
    store
        .config_mut()
        .set_plugin_value("notes", &notes(), "url", Some(&json!("u")))
        .unwrap();
    assert_eq!(
        store.config().plugin_values("notes", &notes()),
        [("url".to_owned(), json!("u"))].into()
    );
}

#[test]
fn a_setting_goes_to_its_file_and_is_found_in_the_other_one() {
    let mut config = Config::default();
    let mut fields = notes();
    let folder = json!("/n");
    config
        .set_plugin_value("notes", &fields, "folder", Some(&folder))
        .unwrap();
    config
        .set_plugin_value("notes", &fields, "url", Some(&json!("u")))
        .unwrap();
    assert!(config.plugin_settings_here.get("notes", "folder").is_some());
    assert!(config.plugin_settings.get("notes", "folder").is_none());

    // A new version of the plugin has it the other way round.
    for field in &mut fields {
        field.this_computer = !field.this_computer;
    }
    let values = config.plugin_values("notes", &fields);
    assert_eq!((&values["folder"], &values["url"]), (&folder, &json!("u")));
    // The next change moves it.
    config
        .set_plugin_value("notes", &fields, "folder", Some(&json!("/m")))
        .unwrap();
    assert!(config.plugin_settings_here.get("notes", "folder").is_none());
    assert_eq!(
        config.plugin_values("notes", &fields)["folder"],
        json!("/m")
    );
    // With both there, the place the field names counts.
    config
        .plugin_settings_here
        .set("notes", "folder", "/old".into());
    assert_eq!(
        config.plugin_values("notes", &fields)["folder"],
        json!("/m")
    );
    // Back to the default: gone from both.
    config
        .set_plugin_value("notes", &fields, "folder", None)
        .unwrap();
    assert!(
        !config
            .plugin_values("notes", &fields)
            .contains_key("folder")
    );
}

#[test]
fn a_date_without_quotes_is_a_text() {
    let config: Config = toml::from_str("[plugin_settings.a]\nday = 2026-01-02").unwrap();
    let fields = fields(&json!([
        {"key": "day", "type": "text", "format": "date", "label": "Day"}
    ]));
    assert_eq!(
        config.plugin_values("a", &fields)["day"],
        json!("2026-01-02")
    );
}

#[test]
fn only_values_that_fit_are_taken_and_no_password() {
    use PluginSettingError::{Misfit, NoSuchField, TooLong};
    let mut config = Config::default();
    let mut set = |key: &str, value| config.set_plugin_value("notes", &notes(), key, Some(&value));
    assert_eq!(set("count", json!(10)), Err(Misfit));
    assert_eq!(set("nothing", json!(1)), Err(NoSuchField));
    assert_eq!(set("token", json!("s3cret")), Err(NoSuchField));
    assert_eq!(config, Config::default());

    let many: Vec<_> = (0..20)
        .map(|n| json!({"key": format!("f{n}"), "type": "text", "label": "L", "lines": 5}))
        .collect();
    let many = fields(&many.into());
    let long = json!("x".repeat(16 * 1024));
    let taken = (0..20)
        .take_while(|n| {
            let key = format!("f{n}");
            let set = config.set_plugin_value("notes", &many, &key, Some(&long));
            assert!(matches!(set, Ok(()) | Err(TooLong)));
            set.is_ok()
        })
        .count();
    assert_eq!(taken, 3);
    assert_eq!(config.plugin_values("notes", &many).len(), 3);
}

/// What a version without these sections makes of the files: it keeps sections it
/// does not know in `settings.toml`, and passes over `plugins` outside of
/// `machine.toml`.
fn save_with_an_older_version(folder: &std::path::Path) {
    let read = |name: &str| -> Table {
        fs::read_to_string(folder.join(name))
            .unwrap_or_default()
            .parse()
            .unwrap()
    };
    let write = |name: &str, table: &Table| {
        fs::write(folder.join(name), toml::to_string_pretty(table).unwrap()).unwrap();
    };
    let mut settings = read("settings.toml");
    for name in ["machine.toml", "state.toml"] {
        let mut table = read(name);
        for key in ["plugin_settings_here", "plugin_passwords", "plugin_answers"] {
            if let Some(value) = table.remove(key) {
                settings.insert(key.to_owned(), value);
            }
        }
        write(name, &table);
    }
    write("settings.toml", &settings);
    let mut secrets = read("secrets.toml");
    secrets.remove("plugins");
    write("secrets.toml", &secrets);
}

#[test]
fn sections_an_older_version_moved_go_back_at_once() {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path();
    let mut store = ConfigStore::open_at(folder).unwrap();
    let config = store.config_mut();
    config
        .set_plugin_value("notes", &notes(), "folder", Some(&json!("/home/u")))
        .unwrap();
    config
        .set_plugin_value("notes", &notes(), "url", Some(&json!("u")))
        .unwrap();
    config.plugin_answers.keep(
        "notes",
        "send",
        "main",
        &[("to".to_owned(), json!("a"))].into(),
    );
    config
        .plugin_passwords
        .note("notes", "token", KeptIn::Keyring);
    store.save().unwrap();
    let saved = store.config().clone();

    save_with_an_older_version(folder);
    let settings = || fs::read_to_string(folder.join("settings.toml")).unwrap();
    assert!(settings().contains("/home/u"), "the older version moves it");

    let store = ConfigStore::open_at(folder).unwrap();
    assert_eq!(store.config(), &saved);
    // Without a change by the user.
    let text = settings();
    for gone in ["/home/u", "plugin_answers", "plugin_passwords", "_here"] {
        assert!(!text.contains(gone), "{gone}: {text}");
    }
    assert!(section(folder, "machine.toml", "plugin_settings_here").is_some());
    assert!(section(folder, "machine.toml", "plugin_passwords").is_some());
    assert!(section(folder, "state.toml", "plugin_answers").is_some());
}

#[test]
fn encrypted_passwords_are_in_the_secrets_only_and_never_shown() {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path();
    let mut store = ConfigStore::open_at(folder).unwrap();
    let passwords = &mut store.config_mut().plugin_passwords;
    passwords.note("notes", "token", KeptIn::Settings("v1:sealed"));
    passwords.note("notes", "other", KeptIn::Keyring);
    passwords.note("mail", "key", KeptIn::Settings("v1:sealed"));
    let shown = format!("{:?}", store.config());
    assert!(shown.contains("token") && !shown.contains("v1:"), "{shown}");
    store.save().unwrap();
    for name in [
        "settings.toml",
        "desktop.toml",
        "machine.toml",
        "state.toml",
    ] {
        let text = fs::read_to_string(folder.join(name)).unwrap();
        assert!(!text.contains("v1:"), "{name}: {text}");
    }
    let again = ConfigStore::open_at(folder).unwrap();
    assert_eq!(again.config(), store.config());
    // An older version leaves them out rather than putting them elsewhere.
    save_with_an_older_version(folder);
    let text = fs::read_to_string(folder.join("settings.toml")).unwrap();
    assert!(!text.contains("v1:"), "{text}");
}

#[test]
fn answers_are_bounded_and_the_oldest_go_first() {
    let answer = |text: &str| Values::from([("a".to_owned(), json!(text))]);
    let mut answers = PluginAnswers::default();
    for n in 0..40 {
        answers.keep("one", "c", &format!("f{n}"), &answer("x"));
        // Used again and again.
        answers.keep("one", "c", "f0", &answer("y"));
    }
    assert_eq!(answers.0.len(), MAX_PLUGIN_ANSWERS);
    assert_eq!(answers.get("one", "c", "f0"), answer("y"));
    assert!(answers.get("one", "c", "f1").is_empty());
    assert_eq!(answers.get("one", "c", "f39"), answer("x"));
    assert!(answers.get("two", "c", "f0").is_empty());
    assert!(answers.get("one", "d", "f0").is_empty());
    for n in 0..200 {
        answers.keep(&format!("p{n}"), "c", "f", &answer("x"));
    }
    assert_eq!(answers.0.len(), MAX_ANSWERS);

    // Too long: not kept, and the older answers are not either.
    let long = "x".repeat(MAX_ANSWER_SIZE);
    answers.keep("p199", "c", "f", &answer(&long));
    assert!(answers.get("p199", "c", "f").is_empty());
    let half = "x".repeat(MAX_ANSWER_SIZE / 2);
    for n in 0..20 {
        answers.keep(&format!("q{n}"), "c", "f", &answer(&half));
    }
    let size: usize = answers.0.iter().map(FormAnswers::size).sum();
    assert!(size <= MAX_ANSWERS_SIZE, "{size}");
    assert_eq!(answers.get("q19", "c", "f"), answer(&half));
    assert!(answers.get("q0", "c", "f").is_empty());

    // The same for what a file holds, and what is no answer is passed over.
    let mut text = String::from("plugin_answers = [1, {plugin = \"a\"},");
    for n in 0..300 {
        let _ = write!(
            text,
            "{{plugin = \"p{n}\", command = \"c\", form = \"f\", values = {{a = 1}}}},"
        );
    }
    let config: Config = toml::from_str(&(text + "]")).unwrap();
    assert_eq!(config.plugin_answers.0.len(), MAX_ANSWERS);
    assert!(!config.plugin_answers.get("p299", "c", "f").is_empty());
    assert!(!format!("{:?}", config.plugin_answers).contains("p299"));
    answers.forget("one");
    assert!(answers.plugins().all(|plugin| plugin != "one"));
}

#[test]
fn everything_saved_is_listed_and_removed_also_without_the_plugin() {
    let mut config: Config = toml::from_str(SETTINGS_TOML).unwrap();
    config.plugin_settings_here = toml::from_str::<Config>(MACHINE_TOML)
        .unwrap()
        .plugin_settings_here;
    config
        .plugin_answers
        .keep("mail", "send", "f", &[("a".to_owned(), json!(1))].into());
    config
        .plugin_passwords
        .note("mail", "token", KeptIn::Keyring);
    let saved = config.saved_for_plugins();
    assert_eq!(
        saved.keys().map(String::as_str).collect::<Vec<_>>(),
        ["Not Installed", "mail", "notes", "odd"]
    );
    assert!(saved["notes"].settings && !saved["notes"].answers);
    assert_eq!(
        saved["mail"],
        SavedForPlugin {
            settings: false,
            passwords: vec!["token".to_owned()],
            answers: true
        }
    );
    for plugin in saved.keys() {
        config.forget_plugin_settings(plugin);
        config.plugin_passwords.remove(plugin, "token");
    }
    assert!(config.saved_for_plugins().is_empty());
    config.version = Config::default().version;
    assert_eq!(config, Config::default());
}

proptest::proptest! {
    /// Whatever is in the sections comes back from the files, and one change of a
    /// plugin's setting changes nothing else.
    #[test]
    fn settings_survive_the_files(
        entries in proptest::collection::btree_map(
            "[a-c]{1,2}",
            proptest::collection::btree_map("[a-z\\. \"]{1,4}", value(), 0..4),
            0..4,
        ),
        plugin in "[a-c]{1,2}",
    ) {
        let mut config = Config::default();
        for (id, values) in &entries {
            for (key, value) in values {
                config.plugin_settings.set(id, key, value.clone());
                config.plugin_settings_here.set(id, key, value.clone());
            }
        }
        let field = fields(&json!([{"key": "url", "type": "text", "label": "U"}]));
        let mut changed = config.clone();
        changed.set_plugin_value(&plugin, &field, "url", Some(&json!("new"))).unwrap();
        let Ok(Value::Table(document)) = Value::try_from(&changed) else {
            panic!("not a table");
        };
        let files: Vec<_> = crate::config::files::split(&document).into_iter().collect();
        let read: Config = Value::Table(crate::config::files::merge(&files)).try_into().unwrap();
        proptest::prop_assert_eq!(&read, &changed);
        for (id, values) in &entries {
            for (key, value) in values {
                if key != "url" {
                    proptest::prop_assert_eq!(read.plugin_settings.get(id, key), Some(value));
                    proptest::prop_assert_eq!(read.plugin_settings_here.get(id, key), Some(value));
                }
            }
        }
    }
}

fn value() -> impl proptest::strategy::Strategy<Value = Value> {
    use proptest::prelude::*;
    let leaf = prop_oneof![
        any::<i64>().prop_map(Value::Integer),
        any::<bool>().prop_map(Value::Boolean),
        ".{0,8}".prop_map(Value::String),
    ];
    leaf.prop_recursive(2, 8, 3, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Value::Array),
            proptest::collection::btree_map("[a-z]{1,3}", inner, 0..3)
                .prop_map(|map| Value::Table(map.into_iter().collect())),
        ]
    })
}

#[test]
fn the_settings_of_one_plugin_are_restored_as_they_were() {
    let before: Config = toml::from_str(
        "[plugin_settings.a]\nold = \"of another version\"\nport = 9\n[plugin_settings.b]\nx = 1",
    )
    .unwrap();
    let mut config: Config =
        toml::from_str("[plugin_settings.b]\nx = 2\n[plugin_settings_here.a]\nfolder = \"/new\"")
            .unwrap();
    config.restore_plugin_settings("a", &before);
    assert_eq!(
        config.plugin_settings.entry("a"),
        before.plugin_settings.entry("a")
    );
    assert_eq!(config.plugin_settings_here.entry("a"), None);
    // Those of other plugins are not touched.
    assert_eq!(
        config.plugin_settings.entry("b"),
        Some(&Value::Table(toml::toml! { x = 2 }))
    );
}

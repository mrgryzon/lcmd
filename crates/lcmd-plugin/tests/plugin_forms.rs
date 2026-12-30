//! Forms, settings and passwords of plugins from the configuration to a real plugin
//! (`python/forms_plugin.py`) and back. Two plugins that are the same but for their id
//! try to get what belongs to the other.

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex, mpsc};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::network::plugin_passwords::{self, credential_id};
use lcmd_core::network::{
    Backend, CredentialMode, CredentialStorage, CredentialStore, EncryptedSettingsStore, Lookup,
    MemoryCredentialStore, NetworkLocation, Secret, lookup_password,
};
use lcmd_core::plugin_command::{self, CommandContext, PluginCommandRun, RememberedChoices};
use lcmd_core::plugins::protocol::form::{FormReply, Values};
use lcmd_core::plugins::{
    AnswerMemory, ChoiceQuestion, Connected, FormQuestion, GivenPassword, PasswordQuestion,
    PluginFileSystemOptions, PluginFileSystems, PluginHost, Questions, SavedPluginSettings,
    field_at_fault, form_passwords, needs_connect,
};
use lcmd_core::secret::Password;
use lcmd_core::{CancelToken, Config, ConfigStore, Location, VfsError};
use serde_json::{Value, json};
use support::{Fixture, PATIENCE, eventually, folder};

const ONE: &str = "org.example.one";
const TWO: &str = "org.example.two";
/// In every password of these tests.
const SECRET: &str = "s3cret";

/// The user: types passwords and fills in forms, or cancels.
#[derive(Default)]
struct User {
    types: Option<&'static str>,
    remember: bool,
    fills_in: Option<Value>,
    /// Leaves a form open until it is cancelled.
    waits: bool,
    asked: Mutex<Vec<PasswordQuestion>>,
    forms: Mutex<Vec<FormQuestion>>,
}

impl User {
    fn typing(password: &'static str) -> Arc<Self> {
        Arc::new(Self {
            types: Some(password),
            ..Self::default()
        })
    }

    fn filling_in(answers: Value) -> Arc<Self> {
        Arc::new(Self {
            fills_in: Some(answers),
            ..Self::default()
        })
    }

    fn dialogs(&self) -> usize {
        self.asked.lock().unwrap().len() + self.forms.lock().unwrap().len()
    }
}

impl Questions for User {
    fn password(&self, question: &PasswordQuestion, _: &CancelToken) -> Option<GivenPassword> {
        self.asked.lock().unwrap().push(question.clone());
        Some(GivenPassword {
            password: Password::new(self.types?),
            remember: self.remember,
        })
    }

    fn choose(&self, _: &ChoiceQuestion, _: &CancelToken) -> Option<String> {
        None
    }

    fn form(&self, question: &FormQuestion, cancel: &CancelToken) -> Option<FormReply> {
        self.forms.lock().unwrap().push(question.clone());
        while self.waits && !cancel.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let values = serde_json::from_value(self.fills_in.clone()?).unwrap();
        Some(FormReply { values })
    }
}

/// What the app has: the configuration, a keyring, and the host with both.
struct World {
    host: Arc<PluginHost>,
    systems: PluginFileSystems,
    settings: Arc<SavedPluginSettings>,
    answers: Arc<AnswerMemory>,
    keyring: Arc<Mutex<MemoryCredentialStore>>,
    locations: Arc<Mutex<Vec<NetworkLocation>>>,
    config: Mutex<Config>,
    key: std::path::PathBuf,
    /// Last: the host above ends the plugins before their folder is removed.
    fixture: Fixture,
}

impl World {
    fn new() -> Option<Self> {
        let fixture = Fixture::new();
        if !fixture.python() {
            return None;
        }
        for id in [ONE, TWO] {
            fixture.write(
                id,
                &[
                    (
                        "plugin.toml",
                        &format!("id = \"{id}\"\n{}", include_str!("python/forms.toml")),
                    ),
                    ("forms_plugin.py", include_str!("python/forms_plugin.py")),
                    (
                        "lcmd_plugin.py",
                        include_str!("../../../plugins/python/lcmd_plugin.py"),
                    ),
                    ("script.json", "{}"),
                ],
            );
        }
        let key = fixture.path().join("credentials.key");
        let keyring: Arc<Mutex<MemoryCredentialStore>> = Arc::default();
        let (ring, key_path) = (Arc::clone(&keyring), key.clone());
        let settings = Arc::new(SavedPluginSettings::new(Arc::new(
            move |saved, plugin, key| {
                let ring = ring.lock().unwrap();
                plugin_passwords::lookup(Some(&*ring), key_path.clone(), saved, plugin, key)
            },
        )));
        let mut options = fixture.options();
        options.forms = true;
        options.settings = Some(Arc::clone(&settings) as _);
        let host = Arc::new(PluginHost::new(options));
        let locations: Arc<Mutex<Vec<NetworkLocation>>> = Arc::default();
        let (ring, key_path, saved) = (Arc::clone(&keyring), key.clone(), Arc::clone(&locations));
        let systems = PluginFileSystems::new(
            Arc::clone(&host),
            PluginFileSystemOptions {
                free_space: None,
                // As the app does it.
                saved_password: Some(Arc::new(move |place, key| {
                    let saved = saved.lock().unwrap();
                    let location = saved.iter().find(|location| {
                        location
                            .plugin_place()
                            .is_some_and(|own| own.is_with(place))
                    })?;
                    let settings = EncryptedSettingsStore::new(
                        key_path.clone(),
                        std::slice::from_ref(location),
                    );
                    let ring = ring.lock().unwrap();
                    match lookup_password(Some(&*ring), &settings, location, key) {
                        Lookup::Found { secret, .. } => Some(Password::new(secret.expose())),
                        _ => None,
                    }
                })),
            },
        );
        systems.set_enabled([ONE.to_owned(), TWO.to_owned()]);
        Some(Self {
            fixture,
            host,
            systems,
            settings,
            answers: Arc::default(),
            keyring,
            locations,
            config: Mutex::default(),
            key,
        })
    }

    /// A saved connection of `plugin`.
    fn connection(&self, plugin: &str, scheme: &str, settings: Value) -> NetworkLocation {
        let uri = format!("lcmd-plugin://{scheme}.{plugin}/");
        let mut location = NetworkLocation::new("Work", &uri).unwrap();
        location.credential = CredentialMode::Stored;
        location.settings = serde_json::from_value(settings).unwrap();
        let mut locations = self.locations.lock().unwrap();
        locations.push(location.clone());
        self.systems.set_connections(
            locations
                .iter()
                .filter_map(NetworkLocation::plugin_connection),
        );
        location
    }

    /// Saves a password of a connection in the keyring, as the app does.
    fn save(&self, location: &NetworkLocation, key: Option<&str>, password: &str) {
        let id = location.credential_id(key).unwrap();
        let mut ring = self.keyring.lock().unwrap();
        ring.set(&id, "Work", &Secret::new(password)).unwrap();
        let mut locations = self.locations.lock().unwrap();
        let saved = locations.iter_mut().find(|saved| saved.id == location.id);
        saved.unwrap().note_password(&id, Backend::Keyring);
    }

    /// Saves the setting `api_key` of `plugin`.
    fn save_setting(&self, storage: CredentialStorage, plugin: &str, password: &str) {
        let mut config = self.config.lock().unwrap();
        plugin_passwords::store(
            storage,
            Some(&mut *self.keyring.lock().unwrap()),
            self.key.clone(),
            &mut config.plugin_passwords,
            plugin,
            "api_key",
            "Forms: Key",
            &Secret::new(password),
        )
        .unwrap();
        self.settings.replace(&config);
    }

    /// What `plugin` does during its next requests of the method `method`.
    fn script(&self, plugin: &str, method: &str, script: &Value) {
        let text = json!({ method: script }).to_string();
        self.fixture.write(plugin, &[("script.json", &text)]);
        let _ = std::fs::remove_file(self.fixture.path().join(plugin).join("got.jsonl"));
    }

    /// What `plugin` got for its last request since [`Self::script`].
    fn got(&self, plugin: &str) -> Value {
        let path = self.fixture.path().join(plugin).join("got.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str(text.lines().last().unwrap()).unwrap()
    }

    fn passwords(&self, plugin: &str, method: &str, asks: &[Value]) {
        let steps: Vec<_> = asks
            .iter()
            .map(|params| json!({"method": "password", "params": params}))
            .collect();
        self.script(plugin, method, &json!({ "steps": steps }));
    }

    fn job(&self, plugin: &str, folder: Location, user: Arc<User>) -> PluginCommandRun {
        let command = plugin_command::commands(&self.host, |id| id == plugin)
            .into_iter()
            .next()
            .unwrap();
        let context = CommandContext {
            folder,
            items: Vec::new(),
            other_folder: Location::local(std::env::temp_dir()),
        };
        PluginCommandRun::new(
            Arc::clone(&self.host),
            command,
            context,
            user,
            RememberedChoices::default(),
        )
        .with_places(self.systems.clone())
        .with_answers(Arc::clone(&self.answers))
    }

    /// Runs the command of `plugin` in `folder`; what it got.
    fn run(&self, plugin: &str, folder: Location, user: &Arc<User>) -> Value {
        let outcome = finish(self.job(plugin, folder, Arc::clone(user)), |_, _| {});
        assert_eq!(outcome, Outcome::Ok);
        self.got(plugin)
    }

    fn connect(&self, location: &NetworkLocation, user: &Arc<User>) -> Result<Connected, VfsError> {
        self.systems.connect(
            &place(location),
            Arc::clone(user) as _,
            &CancelToken::default(),
        )
    }
}

fn place(location: &NetworkLocation) -> Location {
    Location::Remote {
        uri: location.plugin_place().unwrap().to_uri(),
    }
}

/// Runs a job to its end; `started` gets the manager and the id at once.
fn finish(
    run: PluginCommandRun,
    started: impl FnOnce(&JobManager, lcmd_core::jobs::JobId),
) -> Outcome {
    let manager = JobManager::new(1);
    let events: mpsc::Receiver<JobEvent> = manager.subscribe();
    let id = manager.submit(run);
    started(&manager, id);
    loop {
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(PATIENCE).expect("the job ends")
        {
            return outcome;
        }
    }
}

fn local() -> Location {
    Location::local(std::env::temp_dir())
}

fn given(password: &str) -> Value {
    json!({ "password": password })
}

fn refused(code: &str) -> Value {
    json!({ "error": code })
}

#[test]
fn a_command_gets_the_settings_and_the_password_of_the_place_it_was_started_in() {
    let Some(world) = World::new() else { return };
    let saved = json!({"server": "a.test", "proxy_host": "hidden", "gone": 1});
    let work = world.connection(ONE, "mail", saved);
    world.save(&work, None, "s3cret one");
    world.passwords(ONE, "command.run", &[json!({"of": "folder"})]);
    let user = User::typing("s3cret typed");
    let got = world.run(ONE, place(&work), &user);
    assert_eq!(got["answers"], json!([given("s3cret one")]));
    assert_eq!(user.dialogs(), 0, "it is known");
    // Checked: with the default, without what is hidden or not of the form.
    assert_eq!(
        got["params"]["folder"]["place"],
        json!({"scheme": "mail", "connection": work.id, "path": "/",
               "settings": {"server": "a.test", "port": 993, "proxy": false}})
    );

    // The plugin says that it was refused: the user is asked, for this time only.
    let asks = [
        json!({"of": "folder", "wrong": true}),
        json!({"of": "folder"}),
    ];
    world.passwords(ONE, "command.run", &asks);
    let got = world.run(ONE, place(&work), &user);
    assert_eq!(
        got["answers"],
        json!([given("s3cret typed"), given("s3cret one")])
    );
    let asked = user.asked.lock().unwrap().remove(0);
    assert!(asked.wrong);
    let prompt = asked.prompt.unwrap();
    assert!(
        prompt.contains("“Work”") && prompt.contains("“Forms”"),
        "{prompt}"
    );
}

#[test]
fn an_unknown_password_of_the_folder_is_asked_for_and_not_kept() {
    let Some(world) = World::new() else { return };
    let work = world.connection(ONE, "mail", json!({"server": "a.test"}));
    let ask = json!({"of": "folder", "prompt": "For the search"});
    world.passwords(ONE, "command.run", &[ask]);
    let user = User::typing("s3cret typed");
    for times in 1..=2 {
        let got = world.run(ONE, place(&work), &user);
        assert_eq!(got["answers"], json!([given("s3cret typed")]));
        assert_eq!(user.asked.lock().unwrap().len(), times);
    }
    let asked = user.asked.lock().unwrap().remove(0);
    assert_eq!(asked.prompt.as_deref(), Some("For the search"));
    // Declined.
    let got = world.run(ONE, place(&work), &Arc::default());
    assert_eq!(got["answers"], json!([refused("cancelled")]));
    // What was typed for the connection is known to a command.
    world.passwords(ONE, "connect", &[]);
    world.passwords(ONE, "filesystem.connect", &[json!({})]);
    world.connect(&work, &User::typing("s3cret once")).unwrap();
    world.passwords(ONE, "command.run", &[json!({"of": "folder"})]);
    let user = Arc::default();
    let got = world.run(ONE, place(&work), &user);
    assert_eq!(got["answers"], json!([given("s3cret once")]));
    assert_eq!(user.dialogs(), 0);
}

#[test]
fn a_command_gets_no_password_of_a_folder_that_is_not_its_own() {
    let Some(world) = World::new() else { return };
    let work = world.connection(ONE, "mail", json!({"server": "a.test"}));
    world.save(&work, None, "s3cret one");
    // The same connection id with another plugin or kind of place, ids that only look
    // the same, and folders that are no place.
    let id = &work.id;
    let mut folders = vec![place(&work), local()];
    for uri in [
        format!("lcmd-plugin://{id}@mail.{TWO}/"),
        format!("lcmd-plugin://{id}@news.{ONE}/"),
        format!("lcmd-plugin://{id}@mail.{}/", ONE.to_uppercase()),
        format!("lcmd-plugin://{id}@mail.{ONE}./"),
        format!("lcmd-plugin://{id}@mail.{ONE}%00/"),
        format!("lcmd-plugin://{id}@mail.{ONE}@mail.{TWO}/"),
        format!("lcmd-plugin://{id}%40mail.{ONE}%2F@mail.{TWO}/"),
        format!("lcmd-plugin://mail.{ONE}/"),
        format!("sftp://mail.{ONE}/"),
        "lcmd-plugin://".to_owned(),
    ] {
        folders.push(Location::Remote { uri });
    }
    folders.push(Location::Archive {
        container: Box::new(place(&work)),
        inner: ArchivePath("a".into()),
    });
    world.passwords(TWO, "command.run", &[json!({"of": "folder"})]);
    let user = User::typing("s3cret typed");
    for folder in folders {
        let got = world.run(TWO, folder.clone(), &user);
        assert_eq!(
            got["answers"],
            json!([refused("unsupported")]),
            "{folder:?}"
        );
        assert!(got["params"]["folder"]["place"].get("settings").is_none());
        assert!(!got.to_string().contains("a.test"), "{folder:?}");
    }
    assert_eq!(user.dialogs(), 0, "the user is not asked for it either");

    // A plugin that is off has no places.
    world.passwords(ONE, "command.run", &[json!({"of": "folder"})]);
    world.systems.set_enabled([TWO.to_owned()]);
    let got = world.run(ONE, place(&work), &user);
    assert_eq!(got["answers"], json!([refused("unsupported")]));
}

#[test]
fn a_command_gets_another_password_of_its_folder_by_the_field() {
    let Some(world) = World::new() else { return };
    let settings = json!({"server": "a.test", "proxy": true, "proxy_host": "p.test"});
    let work = world.connection(ONE, "mail", settings.clone());
    let other = world.connection(TWO, "mail", settings);
    let spec = &world.systems.available()[0].spec;
    let proxy = form_passwords(spec)[1].1.clone().unwrap();
    world.save(&work, None, "s3cret own");
    world.save(&work, Some(&proxy), "s3cret proxy");
    world.save(&other, Some(&proxy), "s3cret other");
    let asks = [
        json!({"of": "folder", "field": "proxy_password"}),
        json!({"of": "folder", "field": "password"}),
        // A field of another kind of place, one that is no password, and no field.
        json!({"of": "folder", "field": "token"}),
        json!({"of": "folder", "field": "server"}),
        json!({"of": "folder", "field": "none"}),
        // What is only for requests about places.
        json!({"field": "proxy_password"}),
    ];
    world.passwords(ONE, "command.run", &asks);
    let user = Arc::default();
    let got = world.run(ONE, place(&work), &user);
    assert_eq!(
        got["answers"],
        json!([
            given("s3cret proxy"),
            given("s3cret own"),
            refused("invalid_params"),
            refused("invalid_params"),
            refused("invalid_params"),
            refused("unsupported"),
        ])
    );
    assert_eq!(user.dialogs(), 0);

    // Nothing of the place of another plugin, also with its field.
    world.passwords(
        ONE,
        "command.run",
        &[json!({"of": "folder", "field": "proxy_password"})],
    );
    let user = User::typing("s3cret typed");
    let got = world.run(ONE, place(&other), &user);
    assert_eq!(got["answers"], json!([refused("unsupported")]));
    assert_eq!(user.dialogs(), 0);

    // One that is not known is asked for, with the name of the field.
    let unsaved = world.connection(ONE, "mail", json!({"server": "b.test"}));
    let user = User::typing("s3cret typed");
    let got = world.run(ONE, place(&unsaved), &user);
    assert_eq!(got["answers"], json!([given("s3cret typed")]));
    let asked = user.asked.lock().unwrap().remove(0);
    let prompt = asked.prompt.unwrap();
    assert!(prompt.contains("“Password of the proxy”"), "{prompt}");
}

#[test]
fn every_password_of_a_connection_is_its_own() {
    let Some(world) = World::new() else { return };
    let settings = json!({"server": "a.test", "proxy": true, "proxy_host": "p.test"});
    let one = world.connection(ONE, "mail", settings.clone());
    let two = world.connection(TWO, "mail", settings);
    let connect = "filesystem.connect";
    let spec = &world.systems.available()[0].spec;
    let keys: Vec<_> = form_passwords(spec)
        .into_iter()
        .map(|(field, key)| (field.key.clone(), key))
        .collect();
    assert_eq!(keys[0], ("password".to_owned(), None));
    let proxy = keys[1].1.clone().unwrap();
    assert_eq!((keys.len(), keys[1].0.as_str()), (2, "proxy_password"));

    // The user is asked for each, with the name of the field.
    let asks = [
        json!({"field": "password"}),
        json!({"field": "proxy_password"}),
    ];
    world.passwords(ONE, connect, &asks);
    let user = Arc::new(User {
        types: Some("s3cret typed"),
        remember: true,
        ..User::default()
    });
    let connected = world.connect(&one, &user).unwrap();
    let kept: Vec<_> = connected.passwords.keys().cloned().collect();
    assert_eq!(kept, [None, Some(proxy.clone())]);
    let asked = std::mem::take(&mut *user.asked.lock().unwrap());
    assert_eq!(asked[1].prompt.as_deref(), Some("Password of the proxy"));
    assert!(!format!("{connected:?} {asked:?}").contains(SECRET));

    // Saved, each is found for its field, and without a name it is the first.
    world.systems.forget_answers(&one.plugin_place().unwrap());
    world.save(&one, None, "s3cret own");
    world.save(&one, Some(&proxy), "s3cret proxy");
    world.save(&one, Some("proxy_password"), "s3cret key");
    let asks = [
        json!({}),
        json!({"field": "password"}),
        json!({"field": "proxy_password"}),
        json!({"key": "proxy_password"}),
        // A key is no way to a field, and a field of another form is none here.
        json!({"key": proxy}),
        json!({"field": "token"}),
        json!({"field": "server"}),
        json!({"of": "folder"}),
    ];
    world.passwords(ONE, connect, &asks);
    let nobody = Arc::new(User::default());
    world.connect(&one, &nobody).unwrap();
    assert_eq!(
        world.got(ONE)["answers"],
        json!([
            given("s3cret own"),
            given("s3cret own"),
            given("s3cret proxy"),
            given("s3cret key"),
            refused("invalid_params"),
            refused("invalid_params"),
            refused("invalid_params"),
            refused("unsupported"),
        ])
    );
    assert_eq!(nobody.dialogs(), 0);

    // The other plugin has a connection with the same settings, and nothing saved.
    let asks = [
        json!({}),
        json!({"field": "proxy_password"}),
        json!({"key": "proxy_password"}),
    ];
    world.passwords(TWO, connect, &asks);
    let _ = world.connect(&two, &nobody);
    assert_eq!(
        world.got(TWO)["answers"],
        json!([
            refused("cancelled"),
            refused("cancelled"),
            refused("cancelled")
        ])
    );
}

#[test]
fn a_hidden_field_does_not_count_when_a_place_is_opened() {
    let Some(world) = World::new() else { return };
    world.passwords(ONE, "filesystem.connect", &[]);
    let user = Arc::default();
    let hidden = world.connection(ONE, "mail", json!({"server": "a.test", "proxy": false}));
    world.connect(&hidden, &user).unwrap();
    // Shown it does, and what is wrong is named.
    let shown = world.connection(ONE, "mail", json!({"server": "a.test", "proxy": true}));
    let error = world.connect(&shown, &user).unwrap_err().to_string();
    assert!(error.contains("“Proxy” is missing"), "{error}");
}

#[test]
fn the_field_at_fault_gets_to_the_app() {
    let Some(world) = World::new() else { return };
    let work = world.connection(ONE, "mail", json!({"server": "a.test"}));
    for (code, field, found) in [
        ("unavailable", Some("server"), Some("server")),
        ("not_found", Some("server"), Some("server")),
        ("permission_denied", Some("password"), Some("password")),
        ("wrong_password", Some("password"), Some("password")),
        // Of the other form, of no form, and none.
        ("unavailable", Some("group"), None),
        ("not_found", Some("a\u{202e}b"), None),
        ("io", None, None),
    ] {
        let mut error = json!({"code": code, "message": "No server with this name."});
        if let Some(field) = field {
            error["field"] = json!(field);
        }
        world.script(ONE, "filesystem.connect", &json!({ "error": error }));
        let error = world.connect(&work, &Arc::default()).unwrap_err();
        assert_eq!(field_at_fault(&error), found, "{code} {field:?}: {error:?}");
        assert_eq!(needs_connect(&error), code == "wrong_password");
        if code != "wrong_password" {
            assert!(error.to_string().contains("No server"), "{error}");
        }
    }
}

#[test]
fn settings_are_those_of_the_plugin_and_follow_the_configuration() {
    let Some(world) = World::new() else { return };
    let fields = {
        let found = world.host.found(ONE).unwrap();
        found.manifest.unwrap().settings.fields
    };
    let user = Arc::default();
    world.passwords(
        ONE,
        "command.run",
        &[json!({"setting": "api_key"}), json!({"setting": "limit"})],
    );
    let got = world.run(ONE, local(), &user);
    assert_eq!(got["params"]["settings"], json!({"limit": 5}));
    assert_eq!(
        got["answers"],
        json!([refused("password_required"), refused("invalid_params")])
    );

    let config = {
        let mut config = world.config.lock().unwrap();
        config
            .set_plugin_value(ONE, &fields, "limit", Some(&json!(7)))
            .unwrap();
        config
            .set_plugin_value(ONE, &fields, "folder", Some(&json!("/n")))
            .unwrap();
        config.clone()
    };
    assert_eq!(world.settings.replace(&config), [ONE.to_owned()].into());
    assert!(world.settings.replace(&config).is_empty());
    for storage in [CredentialStorage::Automatic, CredentialStorage::Encrypted] {
        world.save_setting(storage, ONE, "s3cret setting");
        let got = world.run(ONE, local(), &user);
        assert_eq!(
            got["params"]["settings"],
            json!({"limit": 7, "folder": "/n"})
        );
        assert_eq!(
            got["answers"],
            json!([given("s3cret setting"), refused("invalid_params")])
        );
        // Not for the other plugin, which asks in the same way.
        world.passwords(TWO, "command.run", &[json!({"setting": "api_key"})]);
        let got = world.run(TWO, local(), &user);
        assert_eq!(got["params"]["settings"], json!({"limit": 5}));
        assert_eq!(got["answers"], json!([refused("password_required")]));
    }
    assert_eq!(user.dialogs(), 0, "a setting never opens a dialog");
}

fn form(fields: &Value) -> Value {
    json!({"steps": [{"method": "form", "params": {"key": "resize", "fields": fields}}]})
}

#[test]
fn a_form_comes_back_with_the_last_answers_but_no_password() {
    let Some(world) = World::new() else { return };
    let fields = json!([
        {"key": "edge", "type": "number", "label": "Edge", "default": 100},
        {"key": "note", "type": "text", "label": "Note", "default": "n"},
        {"key": "sign", "type": "bool", "label": "Sign"},
        {"key": "name", "type": "text", "label": "Name",
         "show_if": {"field": "sign", "is": [true]}},
        {"key": "pass", "type": "secret", "label": "Pass"},
    ]);
    world.script(ONE, "command.run", &form(&fields));
    let answers = json!({"edge": 16, "sign": true, "name": "Ann", "pass": "s3cret form"});
    let user = User::filling_in(answers.clone());
    let got = world.run(ONE, local(), &user);
    assert_eq!(got["answers"], json!([{ "values": answers }]));
    let first = user.forms.lock().unwrap().remove(0);
    assert_eq!(
        (first.plugin.as_str(), first.command.as_str()),
        ("Forms", "Go")
    );
    assert!(first.start().is_empty());

    // What was cleared stays empty; a hidden answer is kept for when it is shown.
    let user = User::filling_in(json!({"edge": 17, "note": "", "sign": false}));
    world.run(ONE, local(), &user);
    let second = user.forms.lock().unwrap().remove(0);
    let last = |value: Value| serde_json::from_value::<Values>(value).unwrap();
    assert_eq!(
        second.start(),
        last(json!({"edge": 16, "note": "", "sign": true, "name": "Ann"}))
    );
    // Cancelled: nothing changes.
    let user = Arc::new(User::default());
    let got = world.run(ONE, local(), &user);
    assert_eq!(got["answers"], json!([refused("cancelled")]));
    let third = user.forms.lock().unwrap().remove(0);
    assert_eq!(
        third.start(),
        last(json!({"edge": 17, "note": "", "sign": false, "name": "Ann"}))
    );
    // Another plugin with the same command and form starts anew.
    world.script(TWO, "command.run", &form(&fields));
    world.run(TWO, local(), &user);
    assert!(user.forms.lock().unwrap().remove(0).start().is_empty());

    // The values of the plugin come first, and what fits no more is left out.
    let fields = json!([
        {"key": "edge", "type": "number", "label": "Edge", "max": 10},
        {"key": "name", "type": "secret", "label": "Name"},
        {"key": "note", "type": "text", "label": "Note"},
    ]);
    let mut script = form(&fields);
    script["steps"][0]["params"]["values"] = json!({"note": "from the plugin"});
    world.script(ONE, "command.run", &script);
    world.run(ONE, local(), &user);
    let fourth = user.forms.lock().unwrap().remove(0);
    assert_eq!(fourth.start(), last(json!({"note": "from the plugin"})));

    // For the configuration, once.
    let kept = world.answers.take_changed().unwrap();
    assert!(world.answers.take_changed().is_none());
    let folder = folder();
    let mut store = ConfigStore::open_at(&folder.path).unwrap();
    store.config_mut().plugin_answers = kept;
    store.save().unwrap();
    let text = std::fs::read_to_string(folder.path.join("state.toml")).unwrap();
    assert!(text.contains("Ann") && !text.contains(SECRET), "{text}");
}

#[test]
fn answers_come_from_the_configuration_unless_there_are_newer_ones() {
    let Some(world) = World::new() else { return };
    let fields = json!([{"key": "edge", "type": "number", "label": "Edge"}]);
    let mut config = Config::default();
    let answers = |edge: i64| Values::from([("edge".to_owned(), json!(edge))]);
    config.plugin_answers.keep(ONE, "go", "resize", &answers(3));
    world.answers.load(&config.plugin_answers);
    world.script(ONE, "command.run", &form(&fields));
    let user = User::filling_in(json!({"edge": 4}));
    world.run(ONE, local(), &user);
    assert_eq!(user.forms.lock().unwrap()[0].start(), answers(3));
    // The configuration changes otherwise before the answers were written to it.
    world.answers.load(&config.plugin_answers);
    let changed = world.answers.take_changed().unwrap();
    assert_eq!(changed.get(ONE, "go", "resize"), answers(4));
    world.answers.forget(ONE);
    world.run(ONE, local(), &user);
    assert!(user.forms.lock().unwrap()[1].start().is_empty());
}

#[test]
fn cancelling_the_job_closes_its_form() {
    let Some(world) = World::new() else { return };
    let fields = json!([{"key": "edge", "type": "number", "label": "Edge"}]);
    world.script(ONE, "command.run", &form(&fields));
    let user = Arc::new(User {
        waits: true,
        // Too late.
        fills_in: Some(json!({"edge": 1})),
        ..User::default()
    });
    let run = world.job(ONE, local(), Arc::clone(&user));
    let outcome = finish(run, |manager, id| {
        eventually("the form is open", || user.dialogs() == 1);
        manager.cancel(id);
    });
    assert_eq!(outcome, Outcome::Cancelled);
    // The dialog was told (it would wait for ever), and its answers are not kept.
    eventually("the form is closed", || Arc::strong_count(&user) == 1);
    assert!(world.answers.take_changed().is_none());
}

#[test]
fn no_password_is_in_files_texts_or_the_environment() {
    let Some(world) = World::new() else { return };
    let settings = json!({"server": "a.test", "proxy": true, "proxy_host": "p.test"});
    let work = world.connection(ONE, "mail", settings);
    world.save(&work, None, "s3cret own");
    let folder = folder();
    let mut store = ConfigStore::open_at(&folder.path).unwrap();
    let asks = [
        json!({"of": "folder"}),
        json!({"setting": "api_key"}),
        json!({"setting": "api_key", "wrong": true}),
    ];
    let mut steps: Vec<_> = asks
        .iter()
        .map(|params| json!({"method": "password", "params": params}))
        .collect();
    let fields = json!([{"key": "pass", "type": "secret", "label": "P"}]);
    steps.push(json!({"method": "form", "params": {"key": "f", "fields": fields}}));
    // In the error too: the plugin says what it got.
    let error = json!({"code": "io", "message": "I got s3cret own, s3cret api and s3cret form"});
    world.script(ONE, "command.run", &json!({"steps": steps, "error": error}));
    let user = User::filling_in(json!({"pass": "s3cret form"}));
    for storage in [CredentialStorage::Automatic, CredentialStorage::Encrypted] {
        world.save_setting(storage, ONE, "s3cret api");
        let run = world.job(ONE, place(&work), Arc::clone(&user));
        let Outcome::Failed(error) = finish(run, |_, _| {}) else {
            panic!("it fails");
        };
        assert!(
            error.contains("I got •••") && !error.contains(SECRET),
            "{error}"
        );
        let got = world.got(ONE);
        assert_eq!(got["answers"].to_string().matches(SECRET).count(), 4);
        assert!(!got["environment"].to_string().contains(SECRET));
        assert!(!got["params"].to_string().contains(SECRET));

        let mut config = world.config.lock().unwrap().clone();
        config.network.locations = world.locations.lock().unwrap().clone();
        config.plugin_answers = world.answers.take_changed().unwrap();
        let shown = format!(
            "{config:?} {:?} {:?} {:?}",
            world.settings,
            world.answers,
            user.forms.lock().unwrap()
        );
        assert!(!shown.contains(SECRET), "{shown}");
        *store.config_mut() = config;
        store.save().unwrap();
        for file in std::fs::read_dir(&folder.path).unwrap() {
            let path = file.unwrap().path();
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            assert!(!text.contains(SECRET), "{}: {text}", path.display());
        }
    }
    // The encrypted one is in its file, and nowhere else.
    let sealed = |name: &str| {
        std::fs::read_to_string(folder.path.join(name))
            .unwrap()
            .contains("v1:")
    };
    assert!(sealed("secrets.toml") && !sealed("machine.toml") && !sealed("settings.toml"));
}

#[test]
fn removing_what_is_saved_for_a_plugin_removes_its_passwords() {
    let Some(world) = World::new() else { return };
    world.save_setting(CredentialStorage::Automatic, ONE, "s3cret one");
    world.save_setting(CredentialStorage::Automatic, TWO, "s3cret two");
    // Without the plugin.
    std::fs::remove_dir_all(world.fixture.path().join(TWO)).unwrap();
    world.host.rescan();
    {
        let mut config = world.config.lock().unwrap();
        assert_eq!(config.saved_for_plugins()[TWO].passwords, ["api_key"]);
        let mut keyring = world.keyring.lock().unwrap();
        plugin_passwords::forget_all(Some(&mut *keyring), &mut config.plugin_passwords, TWO)
            .unwrap();
        config.forget_plugin_settings(TWO);
        assert!(!config.saved_for_plugins().contains_key(TWO));
        let id = |plugin| credential_id(plugin, "api_key").unwrap();
        assert!(!keyring.contains(&id(TWO)).unwrap());
        assert!(keyring.contains(&id(ONE)).unwrap());
        assert_eq!(world.settings.replace(&config), [TWO.to_owned()].into());
    }
    world.passwords(ONE, "command.run", &[json!({"setting": "api_key"})]);
    let got = world.run(ONE, local(), &Arc::default());
    assert_eq!(got["answers"], json!([given("s3cret one")]));
}

//! Forms and settings between the host and a real plugin, the one in Python
//! (`tests/python/test_plugin.py`).

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcmd_plugin_host::protocol::ErrorReply;
use lcmd_plugin_host::protocol::form::{Field, FormReply, FormRequest, MAX_FORMS, MAX_SETTINGS};
use lcmd_plugin_host::protocol::message::PasswordParams;
use lcmd_plugin_host::{
    Callbacks, Event, HostOptions, PluginError, PluginHost, PluginSettings, Problem,
};
use lcmd_vfs::CancelToken;
use lcmd_vfs::secret::Password;
use serde_json::{Value, json};
use support::{Fixture, PYTHON, call, manifest};

const SETTINGS: &str = "[settings]\n\
    [[settings.fields]]\nkey = 'limit'\ntype = 'number'\nlabel = 'Limit'\ndefault = 100\nmin = 1\nmax = 1000\n\
    [[settings.fields]]\nkey = 'name'\ntype = 'text'\nlabel = 'Name'\nrequired = true\n\
    [[settings.fields]]\nkey = 'api_key'\ntype = 'secret'\nlabel = 'Key'\n";

/// The Python test plugin, with `more` in its manifest; `None` without Python.
fn plugin(more: &str) -> Option<Fixture> {
    let fixture = Fixture::new();
    if !fixture.python() {
        return None;
    }
    let text = manifest(
        PYTHON,
        "interpreter = \"python3\"\nfile = \"test_plugin.py\"",
        &[],
    );
    fixture.write(PYTHON, &[("plugin.toml", &format!("{text}{more}"))]);
    Some(fixture)
}

fn host(fixture: &Fixture, change: impl FnOnce(&mut HostOptions)) -> PluginHost {
    let mut options = fixture.options();
    options.forms = true;
    change(&mut options);
    PluginHost::new(options)
}

/// Answers forms with `answers`, or cancels them.
#[derive(Default)]
struct User {
    answers: Option<Value>,
    wait: Duration,
    forms: Mutex<Vec<FormRequest>>,
    named: Mutex<Vec<PasswordParams>>,
}

impl User {
    fn answering(answers: Value) -> Arc<Self> {
        Arc::new(Self {
            answers: Some(answers),
            ..Self::default()
        })
    }
}

impl Callbacks for User {
    fn form(&self, form: &FormRequest, _: &CancelToken) -> Result<FormReply, ErrorReply> {
        self.forms.lock().unwrap().push(form.clone());
        std::thread::sleep(self.wait);
        match &self.answers {
            Some(answers) => Ok(FormReply {
                values: serde_json::from_value(answers.clone()).unwrap(),
            }),
            None => Err(ErrorReply::cancelled()),
        }
    }

    fn named_password(
        &self,
        params: &PasswordParams,
        _: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        self.named.lock().unwrap().push(params.clone());
        Ok(Password::new("of the place"))
    }
}

fn run(host: &PluginHost, method: &str, user: Arc<User>, params: Value) -> lcmd_plugin_host::Call {
    host.open(PYTHON, method, params, user, &CancelToken::default())
        .unwrap()
}

fn form() -> Value {
    json!({
        "key": "resize", "text": "3\u{1b}[1m pictures\u{202e}", "ok": "Re\u{7}size",
        "fields": [
            {"key": "edge", "type": "number", "label": "Longest\u{202e} side", "required": true},
            {"key": "sign", "type": "bool", "label": "Sign", "help": "A\nB"},
            {"key": "passphrase", "type": "secret", "label": "Passphrase",
             "show_if": {"field": "sign", "is": [true]}},
        ],
        "errors": {"edge": "Too\u{1b}[31m small"},
    })
}

#[allow(clippy::needless_pass_by_value)] // shorter at the calls
fn step(method: &str, params: Value) -> Value {
    json!({"method": method, "params": params})
}

#[test]
fn a_command_shows_a_form_and_gets_the_answers() {
    let Some(fixture) = plugin("") else { return };
    // The time the user takes does not count.
    let host = host(&fixture, |options| {
        options.times.reply = Duration::from_secs(1);
    });
    let hello = call(&host, PYTHON, "test.hello", json!({})).unwrap();
    assert_eq!(hello["features"], json!(["forms"]));
    let user = Arc::new(User {
        answers: Some(json!({"edge": 16, "passphrase": "not asked", "other": 1})),
        wait: Duration::from_millis(1500),
        ..User::default()
    });
    let params = json!({"steps": [step("form", form())]});
    let result = run(&host, "command.run", Arc::clone(&user), params).result();
    // Hidden and unknown values do not reach the plugin.
    assert_eq!(
        result.unwrap(),
        json!([{"values": {"edge": 16, "sign": false}}])
    );
    let shown = user.forms.lock().unwrap().remove(0);
    assert_eq!(shown.text, "3 pictures");
    assert_eq!(shown.ok.as_deref(), Some("Resize"));
    assert_eq!(shown.form.fields[0].label, "Longest side");
    assert_eq!(shown.form.fields[1].help.as_deref(), Some("A B"));
    assert_eq!(shown.errors["edge"], "Too small");
}

#[test]
fn forms_are_cancelled_refused_and_counted() {
    let Some(fixture) = plugin("") else { return };
    let host = host(&fixture, |_| {});
    // Cancel.
    let params = json!({"steps": [step("form", form())]});
    let result = run(&host, "command.run", Arc::default(), params.clone()).result();
    assert_eq!(
        result.unwrap(),
        json!([{"error": "cancelled", "message": "cancelled"}])
    );
    // Outside of a command.
    let user = User::answering(json!({"edge": 1}));
    let result = run(&host, "test.ask", Arc::clone(&user), params).result();
    assert_eq!(result.unwrap()[0]["error"], "unsupported");
    // A form that breaks a rule, and answers that do not fit.
    let mut bad = form();
    bad["fields"][0]["type"] = json!("colour");
    let params = json!({"steps": [step("form", bad)]});
    let result = run(&host, "command.run", Arc::clone(&user), params).result();
    assert_eq!(result.unwrap()[0]["error"], "invalid_params");
    assert!(user.forms.lock().unwrap().is_empty());
    let params = json!({"steps": [step("form", form())]});
    let result = run(&host, "command.run", User::answering(json!({})), params).result();
    assert_eq!(result.unwrap()[0]["error"], "internal");
    // Too many.
    let times = usize::from(MAX_FORMS) + 2;
    let params = json!({"steps": [{"method": "form", "params": form(), "times": times}]});
    let result = run(&host, "command.run", Arc::clone(&user), params)
        .result()
        .unwrap();
    let errors: Vec<bool> = result
        .as_array()
        .unwrap()
        .iter()
        .map(|answer| answer["error"] == "unsupported")
        .collect();
    assert_eq!(errors.iter().filter(|refused| **refused).count(), 2);
    assert!(
        errors[usize::from(MAX_FORMS)..]
            .iter()
            .all(|refused| *refused)
    );
    assert_eq!(user.forms.lock().unwrap().len(), usize::from(MAX_FORMS));
}

#[test]
fn a_secret_of_a_form_is_taken_out_of_texts() {
    let Some(fixture) = plugin("") else { return };
    let host = host(&fixture, |_| {});
    let user = User::answering(json!({"edge": 1, "sign": true, "passphrase": "hunter2"}));
    let params = json!({"steps": [step("form", form())], "leak": "passphrase"});
    let mut call = run(&host, "command.run", user, params);
    let mut progress = String::new();
    let error: PluginError = loop {
        match call.next_event() {
            Ok(Some(Event::Progress(found))) => progress += &found.message.unwrap_or_default(),
            Ok(event) => assert!(event.is_some(), "no error"),
            Err(error) => break error,
        }
    };
    assert!(!progress.contains("hunter2"), "{progress}");
    let Problem::Reply(reply) = &error.problem else {
        panic!("{error:?}");
    };
    assert_eq!(reply.message, "refused •••");
    // In what it wrote to standard error too.
    let error = call_crash(&host);
    assert!(error.output.contains("got •••"), "{}", error.output);
    assert!(!format!("{error:?}").contains("hunter2"));
}

fn call_crash(host: &PluginHost) -> PluginError {
    call(host, PYTHON, "test.crash", json!({})).unwrap_err()
}

#[test]
fn without_the_feature_there_are_no_forms() {
    let Some(fixture) = plugin("") else { return };
    let host = fixture.host();
    let hello = call(&host, PYTHON, "test.hello", json!({})).unwrap();
    assert_eq!(hello.get("features"), None);
    let user = User::answering(json!({"edge": 1}));
    let params = json!({"steps": [step("form", form())]});
    let result = run(&host, "command.run", Arc::clone(&user), params).result();
    assert_eq!(result.unwrap()[0]["error"], "unknown_method");
    assert!(user.forms.lock().unwrap().is_empty());
}

struct Saved(Value);

impl PluginSettings for Saved {
    fn values(&self, plugin: &str, _: &[Field]) -> BTreeMap<String, Value> {
        assert_eq!(plugin, PYTHON);
        serde_json::from_value(self.0.clone()).unwrap()
    }

    fn password(&self, _: &str, key: &str, _: &CancelToken) -> Result<Password, ErrorReply> {
        Ok(Password::new(&format!("saved {key}")))
    }
}

#[test]
fn settings_go_with_the_requests_whose_method_has_a_dot() {
    let Some(fixture) = plugin(SETTINGS) else {
        return;
    };
    let settings = |host: &PluginHost| call(host, PYTHON, "test.params", json!({"a": 1})).unwrap();
    // Without saved values: the defaults.
    let plain = host(&fixture, |_| {});
    assert_eq!(
        settings(&plain),
        json!({"a": 1, "settings": {"limit": 100}})
    );
    assert_eq!(
        call(&plain, PYTHON, "params", json!({"a": 1})).unwrap(),
        json!({"a": 1})
    );
    // Declared fields only, never a secret; what does not fit is the default.
    let saved = json!({"limit": 0, "name": "n", "api_key": "k", "old": true});
    let with = host(&fixture, |options| {
        options.settings = Some(Arc::new(Saved(saved)));
    });
    assert_eq!(
        settings(&with),
        json!({"a": 1, "settings": {"limit": 100, "name": "n"}})
    );
    // More than a plugin may have is not sent.
    let long = "[[settings.fields]]\nkey = 'text'\ntype = 'text'\nlabel = 'T'\nlines = 2\n";
    let many: String = (0..5)
        .map(|n| long.replace("'text'\ntype", &format!("'t{n}'\ntype")))
        .collect();
    let Some(fixture) = plugin(&format!("[settings]\n{many}")) else {
        return;
    };
    let big: serde_json::Map<String, Value> = (0..5)
        .map(|n| (format!("t{n}"), "x".repeat(MAX_SETTINGS / 4).into()))
        .collect();
    let too_big = host(&fixture, |options| {
        options.settings = Some(Arc::new(Saved(Value::Object(big))));
    });
    let error = call(&too_big, PYTHON, "test.params", json!({})).unwrap_err();
    assert_eq!(error.problem, Problem::TooLong);
}

#[test]
fn a_plugin_that_declares_no_settings_gets_none() {
    let Some(fixture) = plugin("") else { return };
    let host = host(&fixture, |options| {
        options.settings = Some(Arc::new(Saved(json!({"limit": 1}))));
    });
    assert_eq!(
        call(&host, PYTHON, "test.params", json!({"a": 1})).unwrap(),
        json!({"a": 1})
    );
}

#[test]
fn passwords_named_by_setting_field_and_folder() {
    let Some(fixture) = plugin(SETTINGS) else {
        return;
    };
    let host = host(&fixture, |options| {
        options.settings = Some(Arc::new(Saved(json!({}))));
    });
    let user = Arc::new(User::default());
    let steps = [
        json!({"setting": "api_key"}),
        json!({"of": "folder"}),
        json!({"field": "password"}),
        json!({"setting": "limit"}),
        json!({"field": "root"}),
        json!({"of": "file"}),
        json!({"of": "folder", "setting": "api_key"}),
        json!({"field": "password", "key": "k"}),
        json!({"of": "folder", "field": "password"}),
        json!({"of": "folder", "field": "root"}),
        json!({"of": "folder", "field": "password", "key": "k"}),
    ]
    .map(|params| step("password", params));
    let result = run(
        &host,
        "command.run",
        Arc::clone(&user),
        json!({ "steps": steps }),
    )
    .result()
    .unwrap();
    let got: Vec<&str> = result
        .as_array()
        .unwrap()
        .iter()
        .map(|answer| {
            answer["password"]
                .as_str()
                .or_else(|| answer["error"].as_str())
                .unwrap()
        })
        .collect();
    let invalid = "invalid_params";
    assert_eq!(
        got,
        [
            "saved api_key",
            "of the place",
            "of the place",
            invalid,
            invalid,
            invalid,
            invalid,
            invalid,
            "of the place",
            invalid,
            invalid,
        ]
    );
    assert_eq!(user.named.lock().unwrap().len(), 3);
    // The folder is that of a command; nothing saved is said without asking.
    let plain = fixture.host();
    let steps = [
        step("password", json!({"of": "folder"})),
        step("password", json!({"setting": "api_key"})),
    ];
    let result = run(&plain, "test.ask", user, json!({ "steps": steps }))
        .result()
        .unwrap();
    assert_eq!(result[0]["error"], "unsupported");
    assert_eq!(result[1]["error"], "password_required");
}

/// The forms of the Python helper, on their own (`python/test_helper.py`).
#[test]
fn the_unit_tests_of_the_python_helper_pass() {
    if !Fixture::new().python() {
        return;
    }
    let tests = support::folder();
    for (name, text) in [
        (
            "lcmd_plugin.py",
            include_str!("../../../plugins/python/lcmd_plugin.py"),
        ),
        ("test_helper.py", include_str!("python/test_helper.py")),
    ] {
        std::fs::write(tests.path.join(name), text).unwrap();
    }
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = std::process::Command::new(python)
        .args(["-B", "-m", "unittest", "-v", "test_helper"])
        .current_dir(&tests.path)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
}

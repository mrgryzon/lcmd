//! The examples of "Forms" in `docs/PLUGIN_PROTOCOL.md` are what the code does.

use std::collections::BTreeMap;

use lcmd_plugin_protocol::form::{self, FieldSpec, Form, FormParams, FormReply};
use lcmd_plugin_protocol::message::{Hello, PasswordParams, method};
use lcmd_plugin_protocol::{ErrorCode, Manifest, Message};
use serde_json::{Value, json};

const TEXT: &str = include_str!("../../../docs/PLUGIN_PROTOCOL.md");

/// The content of the code block that starts with this line.
fn block(start: &str) -> &'static str {
    let fence = format!("```{start}\n");
    let text = TEXT.split_once(&fence).expect("the block exists").1;
    text.split_once("\n```").unwrap().0
}

/// The example `name` as a message of which nothing is ignored.
fn message(name: &str) -> Message {
    let json = block(&format!("json {name}"));
    let message = Message::from_bytes(json.as_bytes()).unwrap();
    let own: Value = serde_json::from_slice(&message.to_bytes().unwrap()).unwrap();
    assert_eq!(own, serde_json::from_str::<Value>(json).unwrap(), "{name}");
    message
}

/// The parameters of the request in the example `name`, as `T`, which knows
/// every member of them.
fn params<T: serde::Serialize + serde::de::DeserializeOwned>(name: &str, method: &str) -> T {
    let Message::Request {
        method: found,
        params,
        ..
    } = message(name)
    else {
        panic!("{name} is not a request");
    };
    assert_eq!(found, method);
    let parsed: T = serde_json::from_value(params.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), params, "{name}");
    parsed
}

#[test]
fn the_handshake_says_the_feature() {
    let hello: Hello = params("hello features", method::HELLO);
    assert_eq!(hello.features, [form::FEATURE]);
}

#[test]
fn the_settings_are_valid_and_sent_as_shown() {
    let text = format!(
        "id = 'x'\nname = 'X'\nversion = '1'\nprotocol = 1\n[program]\nfile = 'x'\n{}",
        block("toml settings")
    );
    let settings = Manifest::parse(text.as_bytes()).unwrap().settings;
    assert_eq!(settings.fields.len(), 3);
    let Message::Request { params, .. } = message("settings-request") else {
        panic!("not a request");
    };
    let sent = form::values_to_send(&settings.fields, &BTreeMap::new());
    assert_eq!(params[form::SETTINGS], json!(sent));
}

#[test]
fn the_forms_are_valid() {
    let first: FormParams = params("form", method::FORM);
    let request = first.check().unwrap();
    assert_eq!(request.form.fields.len(), 4);
    let Message::Result { result } = message("form result") else {
        panic!("not a result");
    };
    let reply: FormReply = serde_json::from_value(result).unwrap();
    assert_eq!(
        form::check_answers(&request.form.fields, &reply.values).unwrap(),
        reply.values
    );
    let again = params::<FormParams>("form again", method::FORM)
        .check()
        .unwrap();
    assert_eq!(again.errors.len(), 1);
    assert_eq!(again.values.len(), 1);
    assert!(matches!(
        message("form cancel"),
        Message::Error(reply) if reply.code == ErrorCode::Cancelled
    ));
    assert!(TEXT.contains(&format!("### `{}`", method::FORM)));
}

#[test]
fn the_passwords_and_the_field_at_fault() {
    let field: PasswordParams = serde_json::from_value(request_params("password field")).unwrap();
    assert_eq!(field.field.as_deref(), Some("proxy_password"));
    let setting: PasswordParams =
        serde_json::from_value(request_params("password setting")).unwrap();
    assert_eq!(setting.setting.as_deref(), Some("api_key"));
    let of: PasswordParams = serde_json::from_value(request_params("password of")).unwrap();
    assert_eq!(of.of.as_deref(), Some(PasswordParams::OF_FOLDER));
    let both: PasswordParams = serde_json::from_value(request_params("password of-field")).unwrap();
    assert_eq!(both.of.as_deref(), Some(PasswordParams::OF_FOLDER));
    assert_eq!(both.field.as_deref(), Some("proxy_password"));
    assert!(matches!(
        message("error field"),
        Message::Error(reply) if reply.field.as_deref() == Some("host")
    ));
}

fn request_params(name: &str) -> Value {
    let Message::Request { params, .. } = message(name) else {
        panic!("{name} is not a request");
    };
    params
}

#[test]
fn every_key_of_a_field_and_every_limit_is_documented() {
    let every = FieldSpec {
        required: true,
        default: Some(json!(1)),
        min: Some(0),
        max: Some(0),
        choices: Some(Vec::new()),
        help: Some(String::new()),
        helps: BTreeMap::from([(String::new(), String::new())]),
        labels: BTreeMap::from([(String::new(), String::new())]),
        browse: Some(String::new()),
        lines: Some(0),
        format: Some(String::new()),
        suggest: Some(Vec::new()),
        this_computer: Some(true),
        show_if: Some(form::Condition {
            field: String::new(),
            is: Vec::new(),
        }),
        default_when: vec![form::DefaultWhen {
            field: String::new(),
            is: Vec::new(),
            value: Value::Null,
        }],
        group: Some(String::new()),
        ..FieldSpec::default()
    };
    let section = TEXT.split_once("\n### Fields\n").unwrap().1;
    let section = section.split_once("\n### ").unwrap().0;
    for key in serde_json::to_value(every)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
    {
        assert!(section.contains(&format!("`{key}`")), "{key}");
    }
    for (name, value) in [
        ("Fields of a form", form::MAX_FIELDS),
        ("Groups of a form", form::MAX_GROUPS),
        (
            "Choices of a field in the manifest, and values of `suggest`",
            form::MAX_CHOICES,
        ),
        (
            "Choices of a field of `form`, and values of `suggest`",
            form::MAX_FORM_CHOICES,
        ),
        ("Entries of `default_when` of a field", form::MAX_CONDITIONS),
        (
            "Characters of `help` and of an error at a field",
            form::MAX_HELP,
        ),
        ("Characters of `ok` of a form", form::MAX_BUTTON),
        ("Characters of `text` of a form", form::MAX_FORM_TEXT),
        ("Bytes of a value of one line", form::MAX_VALUE),
        ("Bytes of a value of several lines", form::MAX_LINES_VALUE),
        ("Bytes of the settings of a plugin", form::MAX_SETTINGS),
        (
            "`form` requests of one command",
            usize::from(form::MAX_FORMS),
        ),
    ] {
        let row = TEXT
            .lines()
            .find(|line| line.starts_with(&format!("| {name} |")))
            .unwrap_or_else(|| panic!("no limit “{name}”"));
        let number = row.trim_end_matches(" |").rsplit("| ").next().unwrap();
        assert_eq!(number.replace(',', ""), value.to_string(), "{row}");
    }
    let plain: Manifest = Manifest::parse(block("toml").as_bytes()).unwrap();
    assert_eq!(plain.settings, Form::default());
}

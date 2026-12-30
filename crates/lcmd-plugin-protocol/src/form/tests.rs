use proptest::prelude::*;
use serde_json::json;

use super::*;
use crate::filesystem::FileSystemType;
use crate::manifest::Manifest;

/// A form with every kind and every hint.
const GOOD: &str = r#"
[[groups]]
id = "more"
label = "Advanced"
advanced = true

[[fields]]
key = "security"
type = "choice"
label = "Security"
choices = [{ value = "tls", label = "TLS" }, { value = "starttls", label = "STARTTLS" }]

[[fields]]
key = "port"
type = "number"
label = "Port"
min = 1
max = 65535
required = true
default_when = [
  { field = "security", is = ["tls"], value = 993 },
  { field = "security", is = ["starttls"], value = 143 },
]

[[fields]]
key = "proxy"
type = "bool"
label = "Use a proxy"
group = "more"

[[fields]]
key = "proxy_host"
type = "text"
label = "Proxy"
help = "Name or address."
helps = { pl = "Nazwa lub adres." }
required = true
show_if = { field = "proxy", is = [true] }
group = "more"

[[fields]]
key = "proxy_auth"
type = "bool"
label = "Proxy login"
show_if = { field = "proxy", is = [true] }

[[fields]]
key = "proxy_password"
type = "secret"
label = "Proxy password"
required = true
show_if = { field = "proxy_auth", is = [true] }

[[fields]]
key = "keys"
type = "choices"
label = "Keys"
required = true
default = ["a"]
choices = [{ value = "a", label = "A" }, { value = "b", label = "B" }]

[[fields]]
key = "note"
type = "text"
label = "Note"
lines = 4

[[fields]]
key = "since"
type = "text"
label = "Since"
format = "date"

[[fields]]
key = "word"
type = "text"
label = "Word"
suggest = ["invoice", "offer"]

[[fields]]
key = "target"
type = "text"
label = "Save in"
browse = "folder"

[[fields]]
key = "program"
type = "text"
label = "Program"
browse = "file"
this_computer = false
"#;

fn parse(text: &str) -> Result<Form, ManifestError> {
    toml::from_str::<FormSpec>(text).unwrap().check()
}

fn good() -> Form {
    parse(GOOD).unwrap()
}

fn values(value: Value) -> Values {
    serde_json::from_value(value).unwrap()
}

fn field<'a>(form: &'a Form, key: &str) -> &'a Field {
    form.fields.iter().find(|field| field.key == key).unwrap()
}

#[test]
fn every_kind_and_hint_is_read() {
    let form = good();
    assert_eq!(form.fields.len(), 12);
    assert!(form.groups[0].advanced);
    assert_eq!(
        field(&form, "proxy_host").help_in("pl_PL"),
        Some("Nazwa lub adres.")
    );
    assert_eq!(
        field(&form, "proxy_host").help_in("de"),
        Some("Name or address.")
    );
    assert_eq!(field(&form, "keys").default(), Some(json!(["a"])));
    for (key, hint) in [
        ("note", TextHint::Lines(4)),
        ("since", TextHint::Date),
        ("target", TextHint::Folder),
        ("program", TextHint::File),
        (
            "word",
            TextHint::Suggest(vec!["invoice".into(), "offer".into()]),
        ),
    ] {
        assert_eq!(
            field(&form, key).kind,
            FieldKind::Text {
                default: None,
                hint
            }
        );
    }
    assert!(field(&form, "target").this_computer);
    assert!(!field(&form, "program").this_computer);
    assert!(!field(&form, "note").this_computer);
}

#[test]
#[allow(clippy::too_many_lines)] // a table
fn every_rule_is_checked() {
    let port = r#"{ field = "security", is = ["tls"], value = 993 }"#;
    for (from, to, key) in [
        // Groups.
        (r#"id = "more""#, r#"id = "A b""#, "id"),
        (r#"label = "Advanced""#, r#"label = """#, "label"),
        (r#"group = "more""#, r#"group = "less""#, "group"),
        (
            "advanced = true",
            "advanced = true\n[[groups]]\nid = \"more\"\nlabel = \"M\"",
            "id",
        ),
        // Fields.
        (r#"key = "port""#, r#"key = "security""#, "key"),
        (r#"key = "port""#, r#"key = "Port""#, "key"),
        (r#"type = "choices""#, r#"type = "set""#, "type"),
        (r#"label = "Port""#, "label = \"a\\nb\"", "label"),
        (r#"help = "Name or address.""#, r#"help = " ""#, "help"),
        (
            r#"help = "Name or address.""#,
            "help = \"a\\u202Eb\"",
            "help",
        ),
        (r#"help = "Name or address.""#, "", "help"),
        // min, max, choices.
        (r#"type = "number""#, r#"type = "text""#, "min"),
        ("min = 1\n", "min = 70000\n", "min"),
        (
            r#"type = "bool""#,
            "type = \"bool\"\nchoices = []",
            "choices",
        ),
        (
            r#"choices = [{ value = "a", label = "A" }, { value = "b", label = "B" }]"#,
            "",
            "choices",
        ),
        (
            r#"{ value = "b", label = "B" }"#,
            r#"{ value = "a", label = "B" }"#,
            "choices",
        ),
        (
            r#"{ value = "b", label = "B" }"#,
            r#"{ value = "", label = "B" }"#,
            "choices",
        ),
        (
            r#"{ value = "b", label = "B" }"#,
            r#"{ value = "b", label = "" }"#,
            "label",
        ),
        // Defaults.
        (r#"default = ["a"]"#, r#"default = "a""#, "default"),
        (r#"default = ["a"]"#, r#"default = ["c"]"#, "default"),
        (r#"default = ["a"]"#, r#"default = ["a", "a"]"#, "default"),
        (r#"default = ["a"]"#, "default = [1]", "default"),
        ("max = 65535", "max = 65535\ndefault = 0", "default"),
        ("max = 65535", "max = 65535\ndefault = 'x'", "default"),
        ("max = 65535", "max = 65535\ndefault = 1.5", "default"),
        ("lines = 4", "lines = 4\ndefault = \"a\\rb\"", "default"),
        (
            "format = \"date\"",
            "format = \"date\"\ndefault = \"2026-02-30\"",
            "default",
        ),
        (
            r#"label = "Proxy password""#,
            "label = \"P\"\ndefault = 'x'",
            "default",
        ),
        // Hints.
        ("lines = 4", "lines = 1", "lines"),
        ("lines = 4", "lines = 21", "lines"),
        ("lines = 4", "lines = -1", "lines"),
        (
            r#"suggest = ["invoice", "offer"]"#,
            "suggest = []",
            "suggest",
        ),
        (
            r#"suggest = ["invoice", "offer"]"#,
            r#"suggest = [""]"#,
            "suggest",
        ),
        ("lines = 4", "lines = 4\nbrowse = 'file'", "type"),
        ("lines = 4", "lines = 4\nformat = 'date'", "type"),
        ("lines = 4", "lines = 4\nsuggest = ['a']", "type"),
        ("min = 1\n", "min = 1\nbrowse = 'file'\n", "browse"),
        ("min = 1\n", "min = 1\nlines = 3\n", "lines"),
        ("min = 1\n", "min = 1\nformat = 'date'\n", "format"),
        ("min = 1\n", "min = 1\nsuggest = ['1']\n", "suggest"),
        (
            r#"label = "Proxy password""#,
            "label = \"P\"\nthis_computer = true",
            "this_computer",
        ),
        // show_if and default_when: only a choice or bool above.
        (
            r#"show_if = { field = "proxy_auth""#,
            r#"show_if = { field = "nothing""#,
            "show_if",
        ),
        (
            r#"show_if = { field = "proxy_auth""#,
            r#"show_if = { field = "keys""#,
            "show_if",
        ),
        (
            r#"show_if = { field = "proxy_auth""#,
            r#"show_if = { field = "port""#,
            "show_if",
        ),
        // Itself and a field below: no loops.
        (
            r#"show_if = { field = "proxy_auth""#,
            r#"show_if = { field = "proxy_password""#,
            "show_if",
        ),
        (
            r#"label = "Security""#,
            "label = \"S\"\nshow_if = { field = \"proxy\", is = [true] }",
            "show_if",
        ),
        ("is = [true] }", "is = [] }", "show_if"),
        ("is = [true] }", r#"is = ["yes"] }"#, "show_if"),
        (
            port,
            r#"{ field = "security", is = ["ssl"], value = 993 }"#,
            "default_when",
        ),
        (
            port,
            r#"{ field = "proxy", is = [true], value = 993 }"#,
            "default_when",
        ),
        (
            port,
            r#"{ field = "security", is = ["tls"], value = 0 }"#,
            "default_when",
        ),
        (
            r#"label = "Proxy password""#,
            "label = \"P\"\ndefault_when = [{ field = \"proxy\", is = [true], value = \"x\" }]",
            "default_when",
        ),
    ] {
        assert!(GOOD.contains(from), "{from}");
        match parse(&GOOD.replacen(from, to, 1)) {
            Err(ManifestError::Invalid { key: found, .. }) => assert_eq!(found, key, "{to}"),
            other => panic!("{to}: {other:?}"),
        }
    }
}

fn many(count: usize, one: impl Fn(usize) -> String) -> String {
    (0..count).map(one).collect()
}

/// Later versions may add values: the field is then a plain text.
#[test]
fn an_unknown_browse_or_format_is_as_if_it_were_not_there() {
    let plain = FieldKind::Text {
        default: None,
        hint: TextHint::Plain,
    };
    let fields = "[[fields]]\nkey = 'at'\ntype = 'text'\nlabel = 'At'\nformat = 'time'\n\
        [[fields]]\nkey = 'on'\ntype = 'text'\nlabel = 'On'\nbrowse = 'printer'\n";
    let manifest = Manifest::parse(
        format!(
            "{MANIFEST}[settings]\n{}",
            fields.replace("[[fields]]", "[[settings.fields]]")
        )
        .as_bytes(),
    )
    .unwrap();
    let params = FormParams {
        key: "k".into(),
        fields: toml::from_str::<FormSpec>(fields).unwrap().fields,
        ..FormParams::default()
    };
    for form in [manifest.settings, params.check().unwrap().form] {
        for field in &form.fields {
            assert_eq!(field.kind, plain, "{}", field.key);
            assert!(!field.this_computer);
        }
    }
    let field = |more: &str| {
        parse(&format!(
            "[[fields]]\nkey = 'a'\ntype = 'text'\nlabel = 'A'\n{more}"
        ))
        .map(|mut form| form.fields.remove(0))
    };
    // An unknown one does not count beside a known one.
    let date = field("format = 'date'\nbrowse = 'printer'").unwrap();
    assert!(matches!(
        date.kind,
        FieldKind::Text {
            hint: TextHint::Date,
            ..
        }
    ));
    assert!(!date.this_computer);
    assert!(
        field("browse = 'printer'\nthis_computer = true")
            .unwrap()
            .this_computer
    );
    assert!(field("browse = 'file'\nformat = 'date'").is_err());
}

#[test]
fn the_limits_hold() {
    let fields = |count| {
        many(count, |n| {
            format!("[[fields]]\nkey = 'k{n}'\ntype = 'bool'\nlabel = 'L'\n")
        })
    };
    assert!(parse(&fields(MAX_FIELDS)).is_ok());
    assert!(parse(&fields(MAX_FIELDS + 1)).is_err());
    let groups = |count| many(count, |n| format!("[[groups]]\nid = 'g{n}'\nlabel = 'L'\n"));
    assert!(parse(&groups(MAX_GROUPS)).is_ok());
    assert!(parse(&groups(MAX_GROUPS + 1)).is_err());
    let choices = |count| FieldSpec {
        key: "k".into(),
        kind: "choice".into(),
        label: "L".into(),
        choices: Some(
            (0..count)
                .map(|n| Choice {
                    value: format!("v{n}"),
                    label: "L".into(),
                    labels: BTreeMap::new(),
                })
                .collect(),
        ),
        ..FieldSpec::default()
    };
    for max in [MAX_CHOICES, MAX_FORM_CHOICES] {
        assert!(Form::check(vec![choices(max)], Vec::new(), max).is_ok());
        assert!(Form::check(vec![choices(max + 1)], Vec::new(), max).is_err());
    }
    let form = parse(&format!("{}help = '{}'\n", fields(1), "ż".repeat(MAX_HELP)));
    assert!(form.is_ok());
    assert!(
        parse(&format!(
            "{}help = '{}'\n",
            fields(1),
            "ż".repeat(MAX_HELP + 1)
        ))
        .is_err()
    );
}

#[test]
fn shown_fields_and_defaults_follow_the_values() {
    let form = good();
    let shown = |given: Value| {
        super::shown(&form.fields, &values(given))
            .into_iter()
            .filter(|key| key.starts_with("proxy"))
            .collect::<Vec<_>>()
    };
    assert_eq!(shown(json!({})), ["proxy"]);
    assert_eq!(
        shown(json!({"proxy": true})),
        ["proxy", "proxy_auth", "proxy_host"]
    );
    // A hidden field does not count, whatever it holds.
    assert_eq!(shown(json!({"proxy_auth": true})), ["proxy"]);
    assert_eq!(
        shown(json!({"proxy": true, "proxy_auth": true})),
        ["proxy", "proxy_auth", "proxy_host", "proxy_password"]
    );
    let port = |given: Value| default_value(&form.fields, "port", &values(given));
    // Without a default the first entry of a list is chosen.
    assert_eq!(port(json!({})), Some(json!(993)));
    assert_eq!(port(json!({"security": "starttls"})), Some(json!(143)));
    assert_eq!(port(json!({"security": "gone"})), Some(json!(993)));
    assert_eq!(default_value(&form.fields, "none", &Values::new()), None);
}

fn problem(result: Result<Values, (&Field, SettingProblem)>) -> (String, SettingProblem) {
    match result {
        Err((field, problem)) => (field.key.clone(), problem),
        Ok(values) => panic!("{values:?}"),
    }
}

#[test]
fn settings_of_a_connection_are_checked_and_filled() {
    let form = good();
    let settings = |given: Value| check_settings(&form.fields, &values(given)).map(|v| json!(v));
    // Hidden fields are neither required nor sent, secrets never.
    assert_eq!(
        settings(json!({"proxy_host": "h", "proxy_password": "s", "other": 1})),
        Ok(json!({"port": 993, "proxy": false, "keys": ["a"]}))
    );
    assert_eq!(
        settings(
            json!({"security": "starttls", "proxy": true, "proxy_host": "h", "proxy_auth": true})
        ),
        Ok(json!({
            "security": "starttls", "port": 143, "proxy": true, "proxy_host": "h",
            "proxy_auth": true, "keys": ["a"],
        }))
    );
    for (given, key, problem_) in [
        (
            json!({"proxy": true}),
            "proxy_host",
            SettingProblem::Missing,
        ),
        (json!({"keys": []}), "keys", SettingProblem::Missing),
        (json!({"keys": ["c"]}), "keys", SettingProblem::Invalid),
        (json!({"port": 0}), "port", SettingProblem::Invalid),
        (
            json!({"since": "2025-02-29"}),
            "since",
            SettingProblem::Invalid,
        ),
        (json!({"word": "a\nb"}), "word", SettingProblem::Invalid),
    ] {
        assert_eq!(
            problem(check_settings(&form.fields, &values(given))),
            (key.to_owned(), problem_)
        );
    }
}

#[test]
fn saved_values_that_do_not_fit_give_the_default() {
    let form = good();
    let sent = values_to_send(
        &form.fields,
        &values(json!({
            "security": "gone", "port": 0, "keys": [], "proxy_host": "h",
            "since": "2024-02-29", "other": 1,
        })),
    );
    assert_eq!(
        json!(sent),
        json!({"port": 993, "proxy": false, "keys": [], "since": "2024-02-29"})
    );
}

#[test]
fn answers_are_checked_without_filling_in_defaults() {
    let form = good();
    let answers = check_answers(
        &form.fields,
        &values(json!({
            "security": "tls", "port": 25, "proxy": true, "proxy_host": "h", "proxy_auth": true,
            "proxy_password": "s", "keys": ["b"], "note": "a\n\tb", "word": "", "other": 1,
        })),
    )
    .unwrap();
    assert_eq!(
        json!(answers),
        json!({
            "security": "tls", "port": 25, "proxy": true, "proxy_host": "h", "proxy_auth": true,
            "proxy_password": "s", "keys": ["b"], "note": "a\n\tb",
        })
    );
    let answers = |given: Value| check_answers(&form.fields, &values(given)).map(|v| json!(v));
    // What was cleared stays empty; a hidden password is not sent.
    assert_eq!(
        answers(json!({"port": 1, "keys": ["a"], "proxy_password": "s"})),
        Ok(json!({"port": 1, "proxy": false, "keys": ["a"]}))
    );
    for (given, key, problem_) in [
        (json!({"keys": ["a"]}), "port", SettingProblem::Missing),
        (json!({"port": 1}), "keys", SettingProblem::Missing),
        (
            json!({"port": 1, "keys": ["a"], "proxy": true, "proxy_host": "h", "proxy_auth": true}),
            "proxy_password",
            SettingProblem::Missing,
        ),
        (
            json!({"port": 1, "keys": ["a"], "proxy": true, "proxy_host": "h", "proxy_auth": true,
                   "proxy_password": "a\nb"}),
            "proxy_password",
            SettingProblem::Invalid,
        ),
        (
            json!({"port": 1, "keys": ["a"], "note": "x".repeat(MAX_LINES_VALUE + 1)}),
            "note",
            SettingProblem::Invalid,
        ),
        (
            json!({"port": 1, "keys": ["a"], "word": "x".repeat(MAX_VALUE + 1)}),
            "word",
            SettingProblem::Invalid,
        ),
    ] {
        assert_eq!(
            problem(check_answers(&form.fields, &values(given))),
            (key.to_owned(), problem_)
        );
    }
}

#[test]
fn dates_are_real_days() {
    for good in ["2026-01-31", "2024-02-29", "2000-02-29", "0001-01-01"] {
        assert!(is_date(good), "{good}");
    }
    for bad in [
        "2026-02-29",
        "1900-02-29",
        "2026-04-31",
        "2026-13-01",
        "2026-00-10",
        "2026-01-00",
        "0000-01-01",
        "2026-1-1",
        "+026-01-01",
        "2026/01/01",
        "2026-01-01 ",
        "ż026-01-0",
        "",
    ] {
        assert!(!is_date(bad), "{bad}");
    }
}

#[test]
fn a_field_round_trips_as_a_message() {
    let specs = toml::from_str::<FormSpec>(GOOD).unwrap();
    for spec in &specs.fields {
        let json = serde_json::to_value(spec).unwrap();
        assert_eq!(&serde_json::from_value::<FieldSpec>(json).unwrap(), spec);
    }
}

#[test]
fn a_form_request_is_checked_and_hides_secrets() {
    let params = json!({
        "key": "encrypt", "ok": "Encrypt",
        "fields": [
            {"key": "sign", "type": "bool", "label": "Sign"},
            {"key": "passphrase", "type": "secret", "label": "Passphrase"},
        ],
        "values": {"sign": "yes", "passphrase": "hunter2", "gone": 1},
        "errors": {"passphrase": "Wrong.", "gone": "x"},
    });
    let parsed: FormParams = serde_json::from_value(params.clone()).unwrap();
    assert!(!format!("{parsed:?}").contains("hunter2"));
    let request = parsed.clone().check().unwrap();
    assert_eq!(json!(request.values), json!({"passphrase": "hunter2"}));
    assert_eq!(request.errors.len(), 1);
    assert!(!format!("{request:?}").contains("hunter2"));
    let reply = FormReply {
        values: request.values,
    };
    assert!(!format!("{reply:?}").contains("hunter2"));
    for (member, value, key) in [
        ("key", json!("A b"), "key"),
        ("key", json!("x".repeat(65)), "key"),
        ("ok", json!("x".repeat(MAX_BUTTON + 1)), "ok"),
        ("ok", json!(""), "ok"),
        ("text", json!("x".repeat(MAX_FORM_TEXT + 1)), "text"),
        ("fields", json!([]), "fields"),
        (
            "errors",
            json!({"sign": "x".repeat(MAX_HELP + 1)}),
            "errors",
        ),
    ] {
        let mut changed = params.clone();
        changed[member] = value;
        let changed: FormParams = serde_json::from_value(changed).unwrap();
        match changed.check() {
            Err(ManifestError::Invalid { key: found, .. }) => assert_eq!(found, key),
            other => panic!("{member}: {other:?}"),
        }
    }
}

const MANIFEST: &str = "id = 'x'\nname = 'X'\nversion = '1'\nprotocol = 1\n[program]\nfile = 'x'\n";

#[test]
fn settings_of_the_manifest() {
    let parse = |more: &str| Manifest::parse(format!("{MANIFEST}{more}").as_bytes());
    assert_eq!(parse("").unwrap().settings, Form::default());
    assert_eq!(parse("[settings]\n").unwrap().settings, Form::default());
    let settings = parse(&format!(
        "[settings]\n{}",
        GOOD.replace("[[fields]]", "[[settings.fields]]")
            .replace("[[groups]]", "[[settings.groups]]")
    ))
    .unwrap()
    .settings;
    assert_eq!(settings, good());
    assert!(parse("[[settings.fields]]\nkey = 'a'\ntype = 'x'\nlabel = 'A'\n").is_err());
}

#[test]
fn a_connection_form_may_have_several_passwords_and_choices() {
    let system: FileSystemType = FileSystemType::from_details(
        &toml::from_str(&format!("scheme = 'x'\nlabel = 'X'\n{GOOD}")).unwrap(),
    )
    .unwrap();
    assert_eq!(system.fields, good().fields);
    assert_eq!(system.groups, good().groups);
}

/// Values of any kind for the fields of [`GOOD`], mostly ones that could be.
fn any_values() -> impl Strategy<Value = Values> {
    let value = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        prop_oneof![Just(0_i64), Just(1), Just(993), any::<i64>()].prop_map(Value::from),
        prop_oneof![
            Just("tls".to_owned()),
            Just("starttls".to_owned()),
            Just("2026-01-31".to_owned()),
            Just(String::new()),
            "[a-z\n\u{7}ż]{0,6}",
        ]
        .prop_map(Value::from),
        proptest::collection::vec("[abc]", 0..4).prop_map(Value::from),
    ];
    let key = prop_oneof![
        proptest::sample::select(
            good()
                .fields
                .into_iter()
                .map(|field| field.key)
                .collect::<Vec<_>>()
        ),
        "[a-z]{1,4}",
    ];
    proptest::collection::btree_map(key, value, 0..14)
}

proptest! {
    #[test]
    fn what_passed_once_passes_again_and_stays(given in any_values()) {
        let form = good();
        let fields = &form.fields;
        let shown = super::shown(fields, &given);
        for field in fields {
            let default = default_value(fields, &field.key, &given);
            prop_assert!(default.is_none_or(|value| field.accepts(&value)));
        }
        let sent = values_to_send(fields, &given);
        prop_assert!(sent.keys().all(|key| shown.contains(key.as_str())));
        prop_assert!(!sent.contains_key("proxy_password"));
        prop_assert_eq!(&values_to_send(fields, &sent), &sent);
        if let Ok(settings) = check_settings(fields, &given) {
            prop_assert!(!settings.contains_key("proxy_password"));
            prop_assert_eq!(check_settings(fields, &settings).ok(), Some(settings));
        }
        if let Ok(answers) = check_answers(fields, &given) {
            prop_assert!(answers.keys().all(|key| shown.contains(key.as_str())));
            prop_assert_eq!(check_answers(fields, &answers).ok(), Some(answers));
        }
    }

    #[test]
    fn any_field_is_checked_without_a_panic(
        kind in "text|number|choice|choices|bool|secret|x",
        default in any_values(),
        lines in proptest::option::of(any::<i64>()),
        format in proptest::option::of("date|x"),
        min in proptest::option::of(any::<i64>()),
        max in proptest::option::of(any::<i64>()),
        text in "\\PC{0,12}",
    ) {
        let spec = FieldSpec {
            key: "k".into(),
            kind,
            label: text.clone(),
            default: default.into_values().next(),
            min,
            max,
            lines,
            format,
            help: Some(text.clone()),
            ..FieldSpec::default()
        };
        let _ = Form::check(vec![spec], Vec::new(), MAX_CHOICES);
        let _ = is_date(&text);
    }
}

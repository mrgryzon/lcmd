use lcmd_plugin_host::protocol::form::{FieldSpec, Form, MAX_CHOICES};
use proptest::prelude::*;
use serde_json::json;
use toml::Value as Saved;

use super::*;

fn fields(list: Value) -> Vec<Field> {
    let specs: Vec<FieldSpec> = serde_json::from_value(list).unwrap();
    Form::check(specs, Vec::new(), MAX_CHOICES).unwrap().fields
}

fn mail() -> Vec<Field> {
    fields(json!([
        {"key": "server", "type": "text", "label": "Server"},
        {"key": "proxy", "type": "bool", "label": "Proxy"},
        {"key": "host", "type": "text", "label": "Host",
         "show_if": {"field": "proxy", "is": [true]}},
        {"key": "password", "type": "secret", "label": "Password"},
    ]))
}

fn settings(text: &str) -> BTreeMap<String, Saved> {
    toml::from_str(text).unwrap()
}

#[test]
fn an_edited_connection_keeps_what_the_form_does_not_know() {
    let saved = settings("server='a'\nproxy=true\nhost='h'\nnewer=[1]\npassword='was a text'");
    // Cleared, hidden, unknown, and a password that must not be here.
    let entered = settings("proxy=false\nother=1\npassword='s3cret'");
    assert_eq!(
        merge_settings(&mail(), &saved, &entered),
        settings("proxy=false\nhost='h'\nnewer=[1]")
    );
    let entered = settings("server='b'\nproxy=true");
    assert_eq!(
        merge_settings(&mail(), &saved, &entered),
        settings("server='b'\nproxy=true\nnewer=[1]")
    );
}

fn values() -> impl Strategy<Value = BTreeMap<String, Saved>> {
    let value = prop_oneof![
        any::<bool>().prop_map(Saved::Boolean),
        any::<i64>().prop_map(Saved::Integer),
        "[a-z]{0,3}".prop_map(Saved::String),
    ];
    let key = prop_oneof![
        Just("server".to_owned()),
        Just("proxy".to_owned()),
        Just("host".to_owned()),
        Just("password".to_owned()),
        "[a-c]{1,2}",
    ];
    proptest::collection::btree_map(key, value, 0..6)
}

proptest! {
    #[test]
    fn a_merge_loses_and_invents_nothing(saved in values(), entered in values()) {
        let fields = mail();
        let merged = merge_settings(&fields, &saved, &entered);
        let declared = |key: &str| fields.iter().any(|field| field.key == key);
        prop_assert!(!merged.contains_key("password"));
        for (key, value) in &saved {
            if !declared(key) {
                prop_assert_eq!(merged.get(key), Some(value));
            }
        }
        for (key, value) in &merged {
            let from = if declared(key) { entered.get(key).or(saved.get(key)) } else { saved.get(key) };
            prop_assert_eq!(Some(value), from);
        }
        for key in ["server", "proxy"] {
            prop_assert_eq!(merged.get(key), entered.get(key));
        }
        let shown = entered.get("proxy") == Some(&Saved::Boolean(true));
        if shown || entered.contains_key("host") {
            prop_assert_eq!(merged.get("host"), entered.get("host"));
        } else {
            prop_assert_eq!(merged.get("host"), saved.get("host"));
        }
        // The same form again changes nothing.
        prop_assert_eq!(merge_settings(&fields, &merged, &entered), merged);
    }
}

#[test]
fn answers_are_kept_only_when_they_fit_and_without_passwords() {
    let last = Values::from([
        ("host".to_owned(), json!("h")),
        ("old".to_owned(), json!(1)),
    ]);
    let given: Values = serde_json::from_value(json!({
        "server": "", "proxy": false, "host": "typed", "password": "s3cret", "more": 1
    }))
    .unwrap();
    assert_eq!(
        json!(answers_to_keep(&mail(), &given, &last)),
        json!({"server": "", "proxy": false, "host": "h"})
    );
    let wrong = Values::from([("server".to_owned(), json!(5))]);
    assert_eq!(answers_to_keep(&mail(), &wrong, &last), None);
}

#[test]
fn an_error_without_a_field_names_none() {
    for error in [
        VfsError::Unsupported,
        VfsError::NotFound("x".into()),
        VfsError::Io {
            location: "x".into(),
            source: std::io::Error::other("s"),
        },
    ] {
        assert_eq!(field_at_fault(&error), None);
    }
}

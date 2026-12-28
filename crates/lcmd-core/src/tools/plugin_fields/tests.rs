use std::ffi::OsString;

use serde_json::json;

use super::*;
use crate::{Attrs, Properties};

fn entry(name: &str) -> Entry {
    Entry {
        name: OsString::from(name),
        location: Location::local(format!("/t/{name}")),
        kind: EntryKind::File,
        size: Some(1),
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    }
}

fn provider(details: &str) -> Provider {
    let table = MetadataType::from_details(&toml::from_str(details).unwrap()).unwrap();
    Provider {
        plugin: "org.example.p".into(),
        plugin_name: "P".into(),
        name: table.name.clone(),
        language: "en".into(),
        table,
    }
}

const TABLE: &str = "id = 't'\nname = 'T'\nsuffixes = ['.x']\nmime_types = ['text/plain']\n\
                     [[fields]]\nid = 'f'\nlabel = 'F'\ntype = 'text'";

#[test]
fn keys_are_taken_apart_from_the_right() {
    assert_eq!(
        split_key("plugin.org.example.p.t.f"),
        Some(("org.example.p", "t", "f"))
    );
    for bad in ["plugin.a.b", "plugin...", "size", "plugin.a..c"] {
        assert_eq!(split_key(bad), None, "{bad}");
    }
    assert_eq!(
        keys_in(r#"{entry["plugin.a.t.f"]} {entry["plugin.a.t.f"] + entry["size"]}"#),
        ["plugin.a.t.f"]
    );
}

#[test]
fn values_are_checked_against_their_type() {
    use FieldType as T;
    let ok = |kind, value: Value| FieldValue::from_json(kind, &value);
    assert_eq!(
        ok(T::Text, json!("  a\tb  ")),
        Some(FieldValue::Text("a b".into()))
    );
    for (kind, value) in [
        (T::Text, json!(1)),
        (T::Text, json!("   ")),
        (T::Text, json!("\u{7}\u{8}")),
        (T::Number, json!("1")),
        (T::Size, json!(-1)),
        (T::Size, json!(1.5)),
        (T::Date, json!(1e300)),
        (T::Date, json!("2026-01-01")),
        (T::Duration, json!(-0.5)),
        (T::Duration, json!(1e13)),
        (T::Bool, json!(1)),
        (T::Bool, Value::Null),
    ] {
        assert_eq!(ok(kind, value.clone()), None, "{kind:?} {value}");
    }
    assert_eq!(
        ok(T::Date, json!(-1.5)),
        Some(FieldValue::Date(UNIX_EPOCH - Duration::from_millis(1500)))
    );
    assert_eq!(
        ok(T::Size, json!(u64::MAX)),
        Some(FieldValue::Size(u64::MAX))
    );
}

#[test]
fn values_are_written_by_type() {
    let show =
        |value: FieldValue, unit| value.display(unit, |b| format!("{b} B"), |_| "day".into());
    assert_eq!(show(FieldValue::Number(3.0), Some("pages")), "3 pages");
    assert_eq!(show(FieldValue::Number(29.97), None), "29.97");
    assert_eq!(show(FieldValue::Size(5), Some("x")), "5 B");
    assert_eq!(show(FieldValue::Date(UNIX_EPOCH), None), "day");
    assert_eq!(
        show(FieldValue::Duration(Duration::from_secs(75)), None),
        "1:15"
    );
    assert_eq!(show(FieldValue::Bool(false), None), "no");
}

#[test]
fn a_provider_takes_its_files_only() {
    let store = FieldStore::new(Some(Arc::new(|name: &str, _: &[u8]| {
        name.contains(".md").then(|| "text/plain".to_owned())
    })));
    let found = provider(TABLE);
    assert!(store.applies(&found, &entry("a.X")));
    assert!(store.applies(&found, &entry("a.md")));
    assert!(!store.applies(&found, &entry("a.y")));
    assert!(!store.applies(&found, &entry(".x")));
    let mut folder = entry("a.x");
    folder.kind = EntryKind::Dir;
    assert!(!store.applies(&found, &folder));
    let mut special = entry("a.x");
    special.kind = EntryKind::Special;
    assert!(!store.applies(&found, &special));
    let mut cloud = entry("a.x");
    cloud.attrs.windows_flags = lcmd_vfs::property::win_attr::RECALL_ON_DATA_ACCESS;
    assert!(!store.applies(&found, &cloud));
    let mut remote = entry("a.x");
    remote.location = Location::Remote {
        uri: "sftp://host/a.x".into(),
    };
    assert!(!store.applies(&found, &remote));
}

#[test]
fn the_oldest_files_are_forgotten_when_the_values_take_too_much() {
    let store = FieldStore::default();
    store.set_providers(vec![provider(TABLE)]);
    let text = FieldValue::Text("x".repeat(1024).into());
    let count = MAX_BYTES / 1024 + 10;
    for number in 0..count {
        store.insert(
            FileKey::of(&entry(&format!("{number}.x"))),
            "org.example.p.t",
            vec![("f".into(), Some(text.clone()))],
            None,
        );
    }
    let key = "plugin.org.example.p.t.f";
    assert_eq!(store.value(&entry("0.x"), key), None);
    assert!(
        store
            .value(&entry(&format!("{}.x", count - 1)), key)
            .is_some()
    );
    let cache = store.cache();
    assert!(cache.weight <= MAX_BYTES && cache.files.len() == cache.order.len());
}

#[test]
fn a_column_of_one_field_is_recognised() {
    use crate::config::CustomColumnConfig;
    let key = "plugin.a.t.f";
    let columns = crate::CustomColumns::build(
        &crate::script::ScriptEngine::new(),
        &[
            CustomColumnConfig {
                id: "one".into(),
                template: crate::plugin_field_template(key),
                ..CustomColumnConfig::default()
            },
            CustomColumnConfig {
                id: "two".into(),
                template: format!("a {{entry[\"{key}\"]}}"),
                ..CustomColumnConfig::default()
            },
        ],
    );
    assert_eq!(columns.get("one").unwrap().plugin_field(), Some(key));
    assert_eq!(columns.get("two").unwrap().plugin_field(), None);
    assert_eq!(columns.get("two").unwrap().plugin_keys(), [key]);
}

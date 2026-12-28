//! Fields of files that plugins give, with real processes: the test plugins in
//! Rust (`test_plugin/fields.rs`) and in Python, read by the reader of lcmd-core.

// Not every test file uses all of it.
#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::plugin_fields::{FieldReader, FieldRequest, FieldStore, FieldValue};
use lcmd_core::plugins::{HostOptions, PluginHost};
use lcmd_core::script::{ScriptEngine, ScriptLimits, Template, Utc};
use lcmd_core::{Entry, LocalVfs, Location, Vfs as _};
use support::{Fixture, Folder, PYTHON, RUST, eventually, folder};

struct World {
    reader: FieldReader,
    host: Arc<PluginHost>,
    id: &'static str,
    files: Folder,
    _fixture: Fixture,
}

impl World {
    fn new(id: &'static str, change: impl FnOnce(&mut HostOptions)) -> Option<Self> {
        let fixture = Fixture::new();
        if id == RUST {
            fixture.rust(&[]);
        } else if !fixture.python() {
            return None;
        }
        let mut options = fixture.options();
        options.times.pause = Duration::from_millis(1);
        options.times.pause_limit = Duration::from_millis(1);
        options.failure_limit = 1000;
        change(&mut options);
        let host = Arc::new(PluginHost::new(options));
        let reader = FieldReader::new(Arc::clone(&host), Arc::new(FieldStore::default()));
        reader.set_enabled(&BTreeSet::from([id.to_owned()]));
        Some(Self {
            reader,
            host,
            id,
            files: folder(),
            _fixture: fixture,
        })
    }

    fn rust() -> Self {
        Self::new(RUST, |_| {}).unwrap()
    }

    /// The entry of a new file (or, for a name that ends with `/`, folder).
    fn put(&self, name: &str, contents: &str) -> Arc<Entry> {
        let path = self.files.path.join(name.trim_end_matches('/'));
        if name.ends_with('/') {
            std::fs::create_dir(&path).unwrap();
        } else {
            std::fs::write(&path, contents).unwrap();
        }
        let location = Location::local(path);
        Arc::new(LocalVfs.stat(&location).unwrap())
    }

    fn key(&self, provider: &str, field: &str) -> String {
        format!("plugin.{}.{provider}.{field}", self.id)
    }

    fn keys(&self, provider: &str, fields: &[&str]) -> Vec<String> {
        fields
            .iter()
            .map(|field| self.key(provider, field))
            .collect()
    }

    fn value(&self, entry: &Entry, provider: &str, field: &str) -> Option<FieldValue> {
        self.reader.store().value(entry, &self.key(provider, field))
    }

    fn request(&self, entry: &Arc<Entry>, provider: &str, fields: &[&str]) -> Option<FieldRequest> {
        self.reader
            .request(entry, &self.keys(provider, fields), true)
    }

    fn read(&self, entry: &Arc<Entry>, provider: &str, fields: &[&str]) -> Option<Arc<str>> {
        let request = self
            .request(entry, provider, fields)
            .expect("something to read");
        eventually("the answer", || request.is_done());
        request.error()
    }
}

#[test]
fn values_of_every_type_are_read_and_kept() {
    for id in [RUST, PYTHON] {
        let Some(world) = World::new(id, |_| {}) else {
            continue;
        };
        let entry = world.put("a.facts", "first line\nsecond");
        let all = ["text", "number", "size", "date", "duration", "flag", "none"];
        assert_eq!(world.value(&entry, "facts", "text"), None);
        assert_eq!(world.read(&entry, "facts", &all), None, "{id}");
        let value = |field| world.value(&entry, "facts", field);
        assert_eq!(value("text"), Some(FieldValue::Text("first line".into())));
        assert_eq!(value("number"), Some(FieldValue::Number(17.0)));
        assert_eq!(value("size"), Some(FieldValue::Size(2048)));
        assert_eq!(
            value("date"),
            Some(FieldValue::Date(
                UNIX_EPOCH + Duration::from_millis(86_400_500)
            ))
        );
        assert_eq!(
            value("duration"),
            Some(FieldValue::Duration(Duration::from_secs(75)))
        );
        assert_eq!(value("flag"), Some(FieldValue::Bool(true)));
        assert_eq!(value("none"), None);
        // Nothing is asked twice.
        assert!(world.request(&entry, "facts", &all).is_none());
        // A changed file is read again.
        let changed = world.put("a.facts", "other");
        assert_eq!(world.value(&changed, "facts", "text"), None);
        assert_eq!(world.read(&changed, "facts", &["text"]), None);
        assert_eq!(
            world.value(&changed, "facts", "text"),
            Some(FieldValue::Text("other".into()))
        );
        world.host.shutdown();
    }
}

#[test]
fn what_a_plugin_sends_wrong_or_unasked_is_left_out() {
    let world = World::rust();
    let entry = world.put("a.facts", "x");
    let fields = ["wrong", "negative", "far", "long"];
    assert_eq!(world.read(&entry, "facts", &fields), None);
    for field in ["wrong", "negative", "far"] {
        assert_eq!(world.value(&entry, "facts", field), None, "{field}");
    }
    let Some(FieldValue::Text(long)) = world.value(&entry, "facts", "long") else {
        panic!("no text");
    };
    assert_eq!(long.chars().count(), 1025);
    assert!(long.starts_with("a  x") && long.ends_with('…'));
    // Fields the manifest does not list are never asked for.
    assert!(world.request(&entry, "facts", &["unknown"]).is_none());
    assert_eq!(world.value(&entry, "facts", "unknown"), None);
}

#[test]
fn only_files_of_the_provider_are_read_and_nothing_starts_before() {
    let world = World::rust();
    let other = world.put("a.txt", "x");
    assert!(world.request(&other, "facts", &["text"]).is_none());
    let folder = world.put("d.one/", "");
    assert!(world.request(&folder, "single", &["running"]).is_none());
    assert!(!world.host.status(RUST).running);
    // Providers that take folders get them.
    let folder = world.put("d.facts/", "");
    assert_eq!(world.read(&folder, "facts", &["text"]), None);
    assert_eq!(
        world.value(&folder, "facts", "text"),
        Some(FieldValue::Text("folder".into()))
    );
    // Turned off: nothing is known or asked.
    world.reader.set_enabled(&BTreeSet::new());
    assert_eq!(world.value(&folder, "facts", "text"), None);
    assert!(world.request(&folder, "facts", &["text"]).is_none());
    assert_eq!(world.reader.store().fields(), []);
}

#[test]
fn errors_name_the_plugin_and_are_not_asked_again() {
    let world = World::rust();
    for name in ["fail.facts", "crash.facts"] {
        let entry = world.put(name, "x");
        let error = world.read(&entry, "facts", &["text"]).expect(name);
        assert!(
            error.contains("Test") && !error.contains('\u{7}'),
            "{error}"
        );
        assert_eq!(world.value(&entry, "facts", "text"), None);
        assert!(world.request(&entry, "facts", &["text"]).is_none());
        let providers = world.reader.store().providers();
        assert_eq!(
            world.reader.store().error(&providers[0], &entry),
            Some(error)
        );
    }
    // The plugin is started again after the crash.
    let entry = world.put("after.facts", "x");
    assert_eq!(world.read(&entry, "facts", &["text"]), None);
}

#[test]
fn a_hanging_plugin_is_given_up_and_does_not_delay_others() {
    let world = World::new(RUST, |options| {
        options.times.reply = Duration::from_secs(1);
        options.times.cancel = Duration::from_millis(100);
    })
    .unwrap();
    let hang = world.put("hang.facts", "x");
    let waiting = world.request(&hang, "facts", &["text"]).unwrap();
    let other = world.put("a.many", "x");
    assert_eq!(world.read(&other, "many", &["running"]), None);
    assert!(!waiting.is_done());
    eventually("the time limit", || waiting.is_done());
    assert!(waiting.error().unwrap().contains("Test"));
}

#[test]
fn a_request_that_is_dropped_is_cancelled_and_nothing_is_kept() {
    let world = World::rust();
    let entry = world.put("wait.facts", "x");
    let first = world.request(&entry, "facts", &["text"]).unwrap();
    let second = world.request(&entry, "facts", &["text"]).unwrap();
    eventually("the plugin", || world.host.status(RUST).running);
    drop(first);
    assert!(!second.is_done());
    drop(second);
    assert_eq!(world.value(&entry, "facts", "text"), None);
    // The plugin reacted, so its process stays and takes the next request.
    let other = world.put("b.facts", "x");
    assert_eq!(world.read(&other, "facts", &["text"]), None);
    assert!(world.request(&entry, "facts", &["text"]).is_some());
}

#[test]
fn a_provider_that_takes_one_request_at_a_time_gets_one() {
    let world = World::rust();
    for (provider, suffix) in [("single", "one"), ("many", "many")] {
        let entries: Vec<_> = (0..4)
            .map(|number| world.put(&format!("{number}.{suffix}"), "x"))
            .collect();
        let requests: Vec<_> = entries
            .iter()
            .map(|entry| world.request(entry, provider, &["running"]).unwrap())
            .collect();
        eventually("all answers", || requests.iter().all(FieldRequest::is_done));
        let most = entries
            .iter()
            .filter_map(|entry| match world.value(entry, provider, "running") {
                Some(FieldValue::Number(number)) => Some(number),
                _ => None,
            })
            .fold(0.0, f64::max);
        if provider == "single" {
            assert!((most - 1.0).abs() < f64::EPSILON, "{most}");
        } else {
            assert!(most > 1.0, "{most}");
        }
    }
}

#[test]
fn templates_show_the_values_once_read() {
    let world = World::rust();
    let entry = world.put("a.facts", "Title");
    let engine = ScriptEngine::with_values(
        ScriptLimits::default(),
        Arc::new(Utc),
        Arc::clone(world.reader.store()),
    );
    let template = format!(
        "{{entry[\"{}\"]}}|{{entry[\"{}\"] + 1}}",
        world.key("facts", "text"),
        world.key("facts", "duration")
    );
    let text = Template::compile(
        &engine,
        &format!("{{entry[\"{}\"]}}", world.key("facts", "text")),
    )
    .unwrap();
    assert_eq!(text.render(&entry).unwrap(), "");
    assert_eq!(world.read(&entry, "facts", &["text", "duration"]), None);
    let template = Template::compile(&engine, &template).unwrap();
    assert_eq!(template.render(&entry).unwrap(), "Title|76");
}

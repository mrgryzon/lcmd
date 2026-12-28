//! Fields of files from content plugins, from the reader of lcmd to the library.

#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lcmd_core::plugin_fields::{FieldReader, FieldRequest, FieldStore, FieldValue};
use lcmd_core::plugins::{HostOptions, Origin, PluginFolder, PluginHost};
use lcmd_core::{Entry, LocalVfs, Location, Vfs as _};
use serde_json::{Value, json};
use support::{example, folder, for_windows, install_with, wait_until};

/// With all functions, and with only the two every plugin has.
const KINDS: [&str; 2] = ["wide", "ansi"];

struct World {
    reader: FieldReader,
    host: Arc<PluginHost>,
    kind: String,
    root: PathBuf,
    _guard: Box<dyn Send + Sync>,
}

impl World {
    fn new(kind: &str) -> Self {
        Self::with(kind, |_| {})
    }

    fn with(kind: &str, change: impl FnOnce(&mut HostOptions)) -> Self {
        let (root, guard) = folder();
        let plugins = root.join("plugins");
        let plugin = root.join(format!("{kind}.wdx"));
        std::fs::copy(example(&format!("testwdx_{kind}")), &plugin).unwrap();
        install_with(&plugin, &plugins, &[]);
        let folders = vec![PluginFolder {
            path: plugins,
            origin: Origin::User,
        }];
        let mut options = HostOptions::new(folders, "0.0.0");
        options.times.pause = Duration::from_millis(1);
        options.times.pause_limit = Duration::from_millis(1);
        options.failure_limit = 1000;
        change(&mut options);
        let host = Arc::new(PluginHost::new(options));
        for plugin in host.plugins() {
            assert!(plugin.manifest.is_ok(), "{plugin:?}");
        }
        let reader = FieldReader::new(Arc::clone(&host), Arc::new(FieldStore::default()));
        reader.set_enabled(&BTreeSet::from([format!("totalcmd.{kind}")]));
        Self {
            reader,
            host,
            kind: kind.to_owned(),
            root,
            _guard: guard,
        }
    }

    fn put(&self, name: &str, contents: &str) -> Arc<Entry> {
        let path = self.root.join(name);
        std::fs::write(&path, contents).unwrap();
        self.entry(name)
    }

    /// A file with these values, whose calls are logged.
    fn file(&self, name: &str, mut content: Value) -> Arc<Entry> {
        content["log"] = self.root.join("log").to_str().unwrap().into();
        self.put(name, &content.to_string())
    }

    fn entry(&self, name: &str) -> Arc<Entry> {
        Arc::new(
            LocalVfs
                .stat(&Location::local(self.root.join(name)))
                .unwrap(),
        )
    }

    fn log(&self) -> Vec<String> {
        let path = self.root.join("log");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(path);
        text.lines().map(str::to_owned).collect()
    }

    fn key(&self, field: &str) -> String {
        format!("plugin.totalcmd.{}.wdx.{field}", self.kind)
    }

    fn request(&self, entry: &Arc<Entry>, fields: &[&str]) -> Option<FieldRequest> {
        let keys: Vec<String> = fields.iter().map(|field| self.key(field)).collect();
        self.reader.request(entry, &keys, true)
    }

    /// Reads the fields; the error, if there is one.
    #[track_caller]
    fn read(&self, entry: &Arc<Entry>, fields: &[&str]) -> Option<Arc<str>> {
        let request = self.request(entry, fields).expect("something to read");
        wait_until(|| request.is_done());
        request.error()
    }

    fn value(&self, entry: &Entry, field: &str) -> Option<FieldValue> {
        self.reader.store().value(entry, &self.key(field))
    }

    fn manifest(&self) -> String {
        let folder = self
            .root
            .join("plugins")
            .join(format!("totalcmd.{}", self.kind));
        std::fs::read_to_string(folder.join("plugin.toml")).unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.host.shutdown();
    }
}

#[allow(clippy::unnecessary_wraps)] // as the store gives it
fn text(text: &str) -> Option<FieldValue> {
    Some(FieldValue::Text(text.into()))
}

fn after_epoch(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

#[test]
fn values_of_every_type_are_read() {
    for kind in KINDS {
        let world = World::new(kind);
        let special = if for_windows() && kind == "ansi" {
            "title"
        } else {
            "żółw 🎁"
        };
        let entry = world.file(
            "a.tcd",
            json!({
                "Count": -5, "Big": 5_000_000_000_i64, "Gain": [1.5, "1.50 dB"], "Length": 180,
                "Hour": [7, 5, 9], "Taken": 116_444_736_005_000_000_u64, "Flag": true,
                "Kind": "two", "Title": special, "Wide": "a\tb",
            }),
        );
        let all = [
            "count",
            "big",
            "gain",
            "gain-text",
            "length-s",
            "length-min",
            "hour",
            "taken",
            "flag",
            "kind",
            "title",
            "wide",
            "fault",
        ];
        assert_eq!(world.read(&entry, &all), None, "{kind}");
        let value = |field| world.value(&entry, field);
        assert_eq!(value("count"), Some(FieldValue::Number(-5.0)));
        assert_eq!(value("big"), Some(FieldValue::Size(5_000_000_000)));
        assert_eq!(value("gain"), Some(FieldValue::Number(1.5)));
        assert_eq!(value("gain-text"), text("1.50 dB"));
        assert_eq!(value("length-s"), Some(FieldValue::Number(180.0)));
        assert_eq!(value("length-min"), Some(FieldValue::Number(3.0)));
        assert_eq!(value("hour"), text("07:05:09"));
        let taken = UNIX_EPOCH + Duration::from_millis(500);
        assert_eq!(value("taken"), Some(FieldValue::Date(taken)));
        assert_eq!(value("flag"), Some(FieldValue::Bool(true)));
        assert_eq!(value("kind"), text("two"));
        assert_eq!(value("title"), text(special));
        // Narrow characters where wide ones were announced are no value.
        if kind == "wide" {
            assert_eq!(value("wide"), text("a b"));
        }
        assert_eq!(value("fault"), None);
        let log = world.log();
        assert_eq!(log.len(), all.len(), "{log:?}");
        assert!(log.contains(&"Big 1".to_owned()));
    }
}

/// Runs itself again for each time zone: the plugins get it from the environment.
#[test]
fn dates_are_those_of_the_time_zone() {
    const ZONE: &str = "LCMD_TOTALCMD_ZONE";
    // Windows has one for the whole system.
    if cfg!(windows) {
        return;
    }
    let Ok(hours) = std::env::var(ZONE) else {
        // West and east of London, with and without summer time; what midnight is there in
        // UTC, in winter and in summer.
        for (zone, hours) in [
            ("EST5EDT,M3.2.0,M11.1.0", "5 4"),
            ("CET-1CEST,M3.5.0,M10.5.0/3", "-1 -2"),
            ("JST-9", "-9 -9"),
        ] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "dates_are_those_of_the_time_zone"])
                .env(ZONE, hours)
                .env("TZ", zone)
                .output()
                .unwrap();
            assert!(output.status.success(), "{zone}: {output:?}");
        }
        return;
    };
    let hours: Vec<i64> = hours.split(' ').map(|text| text.parse().unwrap()).collect();
    for kind in KINDS {
        let world = World::new(kind);
        for (day, midnight, hours) in [
            ([2026, 12, 24], 1_798_070_400, hours[0]),
            ([2026, 7, 1], 1_782_864_000, hours[1]),
        ] {
            let entry = world.file(&format!("{}.tcd", day[1]), json!({ "Day": day }));
            assert_eq!(world.read(&entry, &["day"]), None);
            let expected = after_epoch(u64::try_from(midnight + hours * 3600).unwrap());
            let found = world.value(&entry, "day");
            assert_eq!(found, Some(FieldValue::Date(expected)), "{kind} {day:?}");
        }
    }
}

#[test]
fn the_manifest_says_which_files_and_fields() {
    let world = World::new("wide");
    let manifest = world.manifest();
    assert!(
        manifest.contains("suffixes = [\".tcd\", \".txt\"]"),
        "{manifest}"
    );
    for left_out in ["Search", "All text"] {
        assert!(!manifest.contains(left_out), "{manifest}");
    }
    let world = World::new("ansi");
    assert!(world.manifest().contains("all = true"));
    // Folders are files like others.
    std::fs::create_dir(world.root.join("d")).unwrap();
    let entry = world.entry("d");
    assert_eq!(world.read(&entry, &["title", "count"]), None);
    assert_eq!(world.value(&entry, "title"), text("a folder"));
    assert_eq!(world.value(&entry, "count"), None);
}

#[test]
fn only_files_the_plugin_is_for_get_to_it() {
    let world = World::new("wide");
    let right = world.file("a.TXT", json!({ "Title": "x" }));
    assert_eq!(world.read(&right, &["title"]), None);
    assert_eq!(world.value(&right, "title"), text("x"));
    assert_eq!(world.log().len(), 1);
    // The suffix is right, but not the first byte: found out before the plugin is called.
    let content = world.file("b.txt", json!({ "Title": "x" }));
    let path = world.root.join("b.txt");
    let changed = format!(" {}", std::fs::read_to_string(&path).unwrap());
    drop(content);
    let wrong = world.put("b.txt", &changed);
    assert_eq!(world.read(&wrong, &["title"]), None);
    assert_eq!(world.value(&wrong, "title"), None);
    assert_eq!(world.log(), [""; 0]);
    let other = world.file("c.other", json!({ "Title": "x" }));
    assert!(world.request(&other, &["title"]).is_none());
}

#[test]
fn files_can_have_any_name() {
    let world = World::new("wide");
    let names: &[&str] = if cfg!(windows) {
        &["Żółw 1.tcd", "日本.tcd"]
    } else {
        &[
            "Żółw 1.tcd",
            "日本.tcd",
            "a:b?.tcd",
            "nul.tcd",
            "back\\slash.tcd",
            "line\nbreak.tcd",
        ]
    };
    for name in names {
        let entry = world.file(name, json!({ "Title": name.replace('\n', " ") }));
        assert_eq!(world.read(&entry, &["title"]), None, "{name:?}");
        assert_eq!(world.value(&entry, "title"), text(&name.replace('\n', " ")));
    }
}

#[test]
fn nonsense_is_no_value() {
    for kind in KINDS {
        let world = World::new(kind);
        let entry = world.file(
            "a.tcd",
            json!({
                "Big": -1, "Gain": ["no number", ""], "Day": [2026, 2, 31], "Hour": [24, 0, 0],
                "Taken": u64::MAX, "Title": "", "fault": "full",
            }),
        );
        let fields = [
            "big",
            "gain",
            "gain-text",
            "day",
            "hour",
            "taken",
            "title",
            "fault",
        ];
        assert_eq!(world.read(&entry, &fields), None);
        for field in &fields[..7] {
            assert_eq!(world.value(&entry, field), None, "{field}");
        }
        // Without an end, so cut where lcmd cuts every text.
        let Some(FieldValue::Text(long)) = world.value(&entry, "fault") else {
            panic!("no text");
        };
        assert!(long.starts_with("xxx") && long.chars().count() == 1025);
        // Types that are no value: errors, "later", a full text, unknown ones.
        for result in [-1, -2, -3, -4, 0, 9, 12, 99, -77] {
            let entry = world.file(&format!("{result}.tcd"), json!({ "result": result }));
            assert_eq!(world.read(&entry, &["fault"]), None);
            assert_eq!(world.value(&entry, "fault"), None, "{result}");
        }
    }
}

#[test]
fn a_crash_is_told_and_the_next_file_is_read() {
    let world = World::new("wide");
    for fault in ["crash", "panic"] {
        let entry = world.file(&format!("{fault}.tcd"), json!({ "fault": fault }));
        let error = world.read(&entry, &["fault"]).expect(fault);
        assert!(error.contains("wide"), "{error}");
        let entry = world.file(&format!("after {fault}.tcd"), json!({ "Title": "x" }));
        assert_eq!(world.read(&entry, &["title"]), None);
        assert_eq!(world.value(&entry, "title"), text("x"));
    }
}

#[test]
fn a_slow_value_is_stopped_when_nobody_wants_it() {
    let world = World::new("wide");
    let slow = world.file("slow.tcd", json!({ "fault": "wait" }));
    let request = world.request(&slow, &["fault", "title"]).unwrap();
    let log = world.root.join("log");
    let has = |line: &str| std::fs::read_to_string(&log).is_ok_and(|log| log.contains(line));
    wait_until(|| has("waits"));
    drop(request);
    wait_until(|| has("stopped"));
    // The same process goes on, and gets no more questions about that file.
    let next = world.file("next.tcd", json!({ "Title": "x" }));
    assert_eq!(world.read(&next, &["title"]), None);
    assert_eq!(world.value(&next, "title"), text("x"));
    assert_eq!(world.log(), ["Fault 0", "waits", "stopped", "Title 0"]);
}

#[test]
fn a_hanging_plugin_is_given_up() {
    let world = World::with("ansi", |options| {
        options.times.cancel = Duration::from_secs(1);
    });
    let hang = world.file("hang.tcd", json!({ "fault": "hang" }));
    let request = world.request(&hang, &["fault"]).unwrap();
    wait_until(|| world.root.join("log").exists());
    // Without a function to stop it, only the end of the process helps.
    drop(request);
    let begin = Instant::now();
    let next = world.file("next.tcd", json!({ "Title": "x" }));
    assert_eq!(world.read(&next, &["title"]), None);
    assert_eq!(world.value(&next, "title"), text("x"));
    assert!(begin.elapsed() < Duration::from_secs(25));
}

#[test]
fn the_plugin_is_told_that_the_program_ends() {
    let world = World::new("wide");
    let entry = world.file("a.tcd", json!({ "Title": "x" }));
    assert_eq!(world.read(&entry, &["title"]), None);
    world.host.shutdown();
    let settings = world.root.join("plugins/totalcmd.wide/settings");
    wait_until(|| settings.join("contplug.ini.unloaded").exists());
}

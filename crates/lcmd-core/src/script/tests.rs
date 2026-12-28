use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::*;
use crate::property::{Properties, PropertyValue};
use crate::{Attrs, Entry, EntryKind, Location};

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn file(name: &str, size: u64) -> Entry {
    Entry {
        name: name.into(),
        location: Location::local(format!("/dir/{name}")),
        kind: EntryKind::File,
        size: Some(size),
        modified: Some(at(1_700_000_000)),
        created: None,
        attrs: Attrs {
            unix_mode: Some(0o100_644),
            uid: Some(1000),
            gid: Some(100),
            ..Attrs::default()
        },
        content_type: None,
        extra: Properties::new([
            ("archive.method".into(), PropertyValue::text("deflate")),
            ("archive.crc".into(), PropertyValue::UInt(u64::MAX)),
            ("accessed".into(), PropertyValue::Time(at(1_600_000_000))),
        ]),
    }
}

fn dir(name: &str) -> Entry {
    Entry {
        kind: EntryKind::Dir,
        size: None,
        extra: Properties::default(),
        ..file(name, 0)
    }
}

fn render(source: &str, entry: &Entry) -> Result<String, ScriptError> {
    Template::compile(&ScriptEngine::new(), source)?.render(entry)
}

fn ok(source: &str, entry: &Entry) -> String {
    render(source, entry).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn is_limit(result: &Result<String, ScriptError>, expected: ScriptLimit) -> bool {
    let hit = matches!(result, Err(ScriptError::Limit { limit, .. }) if *limit == expected);
    assert!(hit, "expected {expected:?}, got {result:?}");
    hit
}

#[test]
fn renders_standard_and_extra_properties() {
    let entry = file("report.tar.gz", 2048);
    assert_eq!(
        ok("{name}|{ext}|{size}|{kind}", &entry),
        "report.tar.gz|gz|2048|file"
    );
    assert_eq!(
        ok("{is_dir} {is_link} {hidden}", &entry),
        "false false false"
    );
    assert_eq!(ok("{modified}", &entry), "2023-11-14 22:13:20");
    assert_eq!(ok("{accessed}", &entry), "2020-09-13 12:26:40");
    assert_eq!(ok(r#"{entry["archive.method"]}"#, &entry), "deflate");
    assert_eq!(ok(r#"{entry["unix.uid"] + 1}"#, &entry), "1001");
    // UInt beyond i64 saturates.
    assert_eq!(
        ok(r#"{entry["archive.crc"] == 9223372036854775807}"#, &entry),
        "true"
    );
    assert_eq!(ok(r#"{entry["unix.mode"]}"#, &entry), "33188");
    assert_eq!(
        ok("Size: {size} B, {{literal}}", &entry),
        "Size: 2048 B, {literal}"
    );
    assert_eq!(ok("{ `${name}!` }", &entry), "report.tar.gz!");
    assert_eq!(
        ok("{ if size > 1000 { \"big\" } else { \"small\" } }", &entry),
        "big"
    );
    assert_eq!(ok("{ let s = size * 2; s }-{ size }", &entry), "4096-2048");
    assert_eq!(ok("{ #{a: \"}\"}.a }", &entry), "}");
    assert_eq!(ok("{{{name}}}", &entry), "{report.tar.gz}");
    assert_eq!(
        ok("{ let kib = size / 1024; kib + \" KiB\" }", &entry),
        "2 KiB"
    );
    assert_eq!(
        ok("{ switch ext { \"gz\" => \"gzip\", _ => \"?\" } }", &entry),
        "gzip"
    );
    assert_eq!(ok("{ name.len() } { size >> 10 }", &entry), "13 2");
    let shared = Arc::new(entry);
    let template = Template::compile(&ScriptEngine::new(), "{entry[\"name\"]}").unwrap();
    assert_eq!(template.render(&shared).unwrap(), "report.tar.gz");
    assert_eq!(template.source(), "{entry[\"name\"]}");
}

#[test]
fn missing_properties_are_unit_and_render_empty() {
    let folder = dir("src");
    assert_eq!(ok("[{ext}][{size}][{created}]", &folder), "[][][]");
    assert_eq!(ok(r#"[{entry["archive.method"]}]"#, &folder), "[]");
    assert_eq!(ok(r#"{entry["nope.key"] == ()}"#, &folder), "true");
    assert_eq!(ok("{size == ()}", &folder), "true");
    assert_eq!(
        ok(
            "[{fmt_size(size)}][{format(created, \"%Y\")}][{octal(size)}]",
            &folder
        ),
        "[][][]"
    );
    assert_eq!(ok("{is_dir} {kind}", &folder), "true directory");
    // Arithmetic on a missing value is an error, not a panic.
    assert!(matches!(
        render("{size + 1}", &folder),
        Err(ScriptError::Runtime { .. })
    ));
}

#[test]
fn helper_functions() {
    let entry = file("photo.JPG", 1_500_000);
    assert_eq!(ok("{fmt_size(size)}", &entry), "1.43 MiB");
    assert_eq!(ok("{fmt_size_iec(size)}", &entry), "1.43 MiB");
    assert_eq!(ok("{fmt_size_si(size)}", &entry), "1.50 MB");
    assert_eq!(ok("{fmt_size(-1)}", &entry), "0 B");
    assert_eq!(ok(r#"{octal(entry["unix.mode"] & 0o7777)}"#, &entry), "644");
    assert_eq!(
        ok(r#"{mode_string(entry["unix.mode"])}"#, &entry),
        "-rw-r--r--"
    );
    assert_eq!(ok("{attr_string(0x21)}", &entry), "RA");
    assert_eq!(ok("[{pad_left(size, 9)}]", &entry), "[  1500000]");
    assert_eq!(ok("[{pad_right(ext, 5)}]", &entry), "[JPG  ]");
    assert_eq!(ok("[{pad_left(42, 5, '0')}]", &entry), "[00042]");
    assert_eq!(ok("[{pad_left(name, 2)}]", &entry), "[photo.JPG]");
    assert_eq!(ok("[{pad_left(created, 2)}]", &entry), "[  ]");
    assert_eq!(
        ok("{stem(name)}|{basename(\"/a/b.c\")}", &entry),
        "photo|b.c"
    );
    assert_eq!(
        ok("{ext.to_lower()}|{name.to_upper()}", &entry),
        "jpg|PHOTO.JPG"
    );
    assert_eq!(
        ok("{text(modified)}|{text(())}|{text(1.5)}", &entry),
        "2023-11-14 22:13:20||1.5"
    );
    assert_eq!(ok("{ size / 1000 }", &entry), "1500");
    assert_eq!(ok("{ (size / 1000.0).round() }", &entry), "1500.0");
    assert_eq!(ok("{ [1, 2, 3].map(|x| x * 2).len() }", &entry), "3");
    assert_eq!(ok("{ name.contains(\"JPG\") && !is_dir }", &entry), "true");
}

#[test]
fn time_functions_with_utc_default_and_injected_formatter() {
    /// A fixed UTC+2 zone, as the app's glib-backed formatter would give.
    struct PlusTwo;
    impl TimeFormatter for PlusTwo {
        fn civil(&self, time: SystemTime) -> CivilTime {
            CivilTime {
                utc_offset: 7200,
                zone: Cow::Borrowed("EET"),
                ..CivilTime::utc(time + Duration::from_secs(7200))
            }
        }
    }

    let entry = file("a", 1);
    assert_eq!(
        ok("{format(modified, \"%d.%m.%Y %H:%M\")}", &entry),
        "14.11.2023 22:13"
    );
    assert_eq!(ok("{modified.format(\"%F\")}", &entry), "2023-11-14");
    assert_eq!(ok("{unix(modified)}", &entry), "1700000000");
    assert_eq!(
        ok("{modified > accessed} {modified - accessed}", &entry),
        "true 100000000"
    );
    assert_eq!(ok("{time(0)}", &entry), "1970-01-01 00:00:00");
    assert_eq!(ok("{modified.to_string()}", &entry), "2023-11-14 22:13:20");

    let engine = ScriptEngine::with_options(ScriptLimits::default(), Arc::new(PlusTwo));
    let template =
        Template::compile(&engine, "{modified}|{format(modified, \"%H:%M %z %Z\")}").unwrap();
    assert_eq!(
        template.render(&entry).unwrap(),
        "2023-11-15 00:13:20|00:13 +0200 EET"
    );
    assert_eq!(engine.format_time(at(0), "%R"), "02:00");
}

#[test]
fn compile_errors_have_template_positions() {
    let engine = ScriptEngine::new();
    let error = Template::compile(&engine, "ab {size +} cd").unwrap_err();
    assert!(matches!(error, ScriptError::Syntax { .. }), "{error}");
    assert_eq!(error.position().map(|position| position.line), Some(1));

    // Undefined variables are compile errors (strict variables).
    let error = Template::compile(&engine, "x\n  {siz}").unwrap_err();
    assert!(matches!(error, ScriptError::Syntax { .. }), "{error}");
    assert_eq!(error.position(), Some(SourcePosition::new(2, 4)));
    assert!(error.to_string().contains("siz"), "{error}");

    let error = Template::compile(&engine, "{name} {").unwrap_err();
    assert_eq!(
        error,
        ScriptError::UnterminatedPlaceholder {
            position: SourcePosition::new(1, 8)
        }
    );
    assert!(error.to_string().contains("line 1, column 8"), "{error}");

    // Runtime errors point into the template too.
    let template = Template::compile(&engine, "ok {\n  name + undefined_fn() }").unwrap();
    let error = template.render(&file("a", 1)).unwrap_err();
    assert!(matches!(error, ScriptError::Runtime { .. }), "{error}");
    assert_eq!(error.position().map(|position| position.line), Some(2));
}

#[test]
fn sandbox_limits_and_disabled_features() {
    let engine = ScriptEngine::new();
    let entry = file("a", 1);
    let run = |source: &str| Template::compile(&engine, source).and_then(|t| t.render(&entry));

    let started = Instant::now();
    assert!(is_limit(&run("{ loop { } }"), ScriptLimit::Operations));
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(is_limit(
        &run("{ let s = \"xxxxxxxx\"; loop { s += s; } }"),
        ScriptLimit::StringSize
    ));
    assert!(is_limit(
        &run("{ pad_left(name, 100000000) }"),
        ScriptLimit::StringSize
    ));
    assert!(is_limit(
        &run("{ let a = [1]; loop { a += a; } }"),
        ScriptLimit::ArraySize
    ));
    assert!(is_limit(
        &run("{ fn f(n) { f(n + 1) } f(0) }"),
        ScriptLimit::CallLevels
    ));
    let deep = format!("{{ {}1{} }}", "(".repeat(200), ")".repeat(200));
    assert!(is_limit(&run(&deep), ScriptLimit::ExpressionDepth));
    // `eval` and modules are unavailable; printing is silent.
    assert!(matches!(
        run("{ eval(\"1\") }"),
        Err(ScriptError::Syntax { .. })
    ));
    assert!(run("{ import \"x\" as y; 1 }").is_err());
    assert_eq!(run("{ print(\"x\"); debug(1); 2 }").unwrap(), "2");
    // Entry variables are constants.
    assert!(run("{ name = \"x\"; name }").is_err());
    // Custom limits apply.
    let tight = ScriptEngine::with_options(
        ScriptLimits {
            max_operations: 10,
            ..ScriptLimits::default()
        },
        Arc::new(Utc),
    );
    assert_eq!(tight.limits().max_operations, 10);
    let template = Template::compile(&tight, "{ let x = 0; while x < 100 { x += 1; } x }").unwrap();
    assert!(is_limit(&template.render(&entry), ScriptLimit::Operations));
}

#[test]
fn expressions_for_filters_and_sort_keys() {
    let engine = ScriptEngine::new();
    let big = file("b.txt", 5000);
    let small = file("a.txt", 10);
    let filter = Expression::compile(&engine, "size > 1000 && ext == \"txt\"").unwrap();
    assert!(filter.eval_bool(&big).unwrap());
    assert!(!filter.eval_bool(&small).unwrap());
    let not_bool = Expression::compile(&engine, "size").unwrap();
    assert!(matches!(
        not_bool.eval_bool(&big),
        Err(ScriptError::Runtime { .. })
    ));
    assert_eq!(not_bool.eval_text(&big).unwrap(), "5000");
    assert!(not_bool.sort_value(&small).unwrap() < not_bool.sort_value(&big).unwrap());
}

#[test]
fn sort_values_follow_the_typed_result() {
    let engine = ScriptEngine::new();
    let sort = |source: &str, entries: &[Entry]| -> Vec<String> {
        let template = Template::compile(&engine, source).unwrap();
        let mut keyed: Vec<(SortValue, String)> = entries
            .iter()
            .map(|entry| {
                (
                    template.sort_value(entry).unwrap(),
                    entry.name.to_string_lossy().into_owned(),
                )
            })
            .collect();
        keyed.sort_by(|left, right| left.0.cmp(&right.0));
        keyed.into_iter().map(|(_, name)| name).collect()
    };
    let mut old = file("old", 900);
    old.modified = Some(at(10));
    let entries = [file("file10", 100), file("File9", 20), old, dir("adir")];

    // Numbers sort numerically; a missing size (directory) sorts first.
    assert!(
        Template::compile(&engine, "{size}")
            .unwrap()
            .is_single_expression()
    );
    assert_eq!(sort("{size}", &entries), ["adir", "File9", "file10", "old"]);
    // Strings sort naturally and case-insensitively, with or without literal text.
    assert_eq!(sort("{name}", &entries), ["adir", "File9", "file10", "old"]);
    assert!(
        !Template::compile(&engine, "<{name}>")
            .unwrap()
            .is_single_expression()
    );
    assert_eq!(
        sort("<{name}>", &entries),
        ["adir", "File9", "file10", "old"]
    );
    // Literal text makes the key text; natural order puts "#20" before "#100".
    assert_eq!(
        sort("#{size}", &entries),
        ["adir", "File9", "file10", "old"]
    );
    // Times sort chronologically.
    assert_eq!(sort("{modified}", &entries)[0], "old");
    // A formatted size is text: "1.00 KiB"-style strings sort naturally.
    assert_eq!(sort("{fmt_size(size)}", &entries)[0], "adir");
}

#[test]
fn engine_and_templates_are_send_and_sync() {
    fn check<T: Send + Sync + Clone + 'static>() {}
    check::<ScriptEngine>();
    check::<Template>();
    check::<Expression>();
    check::<SortValue>();
    check::<ScriptError>();

    let engine = ScriptEngine::new();
    let template = Arc::new(Template::compile(&engine, "{name}:{fmt_size(size)}").unwrap());
    let handles: Vec<_> = (0..4)
        .map(|index| {
            let template = Arc::clone(&template);
            std::thread::spawn(move || template.render(&file(&format!("f{index}"), 1024)))
        })
        .collect();
    for (index, handle) in handles.into_iter().enumerate() {
        assert_eq!(
            handle.join().unwrap().unwrap(),
            format!("f{index}:1.00 KiB")
        );
    }
}

const BENCH_TEMPLATE: &str =
    "{name} { if is_dir { \"<DIR>\" } else { fmt_size(size) } } {format(modified, \"%F %R\")}";

#[test]
fn renders_many_entries_quickly() {
    let engine = ScriptEngine::new();
    let template = Template::compile(&engine, BENCH_TEMPLATE).unwrap();
    let entries: Vec<Arc<Entry>> = (0..10_000_u64)
        .map(|index| Arc::new(file(&format!("file{index}.txt"), index * 37)))
        .collect();
    let started = Instant::now();
    let mut total = 0;
    for entry in &entries {
        total += template.render(entry).unwrap().len();
    }
    let mut keys: Vec<SortValue> = entries
        .iter()
        .map(|entry| template.sort_value(entry).unwrap())
        .collect();
    keys.sort();
    assert!(total > 0);
    // Generous for debug builds on slow CI machines; typically well under a second.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
}

/// Micro-benchmark: `cargo test -p lcmd-core --release -- --ignored bench_render`.
#[test]
#[ignore = "benchmark; prints timings"]
fn bench_render_100k() {
    let engine = ScriptEngine::new();
    let entries: Vec<Arc<Entry>> = (0..100_000_u64)
        .map(|index| Arc::new(file(&format!("file{index}.txt"), index)))
        .collect();
    for source in [
        "{name}",
        "{fmt_size(size)}",
        BENCH_TEMPLATE,
        r#"{entry["archive.method"]}"#,
    ] {
        let template = Template::compile(&engine, source).unwrap();
        let started = Instant::now();
        for entry in &entries {
            std::hint::black_box(template.render(entry).unwrap());
        }
        let render = started.elapsed();
        let started = Instant::now();
        let mut keys: Vec<SortValue> = entries
            .iter()
            .map(|entry| template.sort_value(entry).unwrap())
            .collect();
        keys.sort();
        println!(
            "{source}: render {render:?}, sort keys + sort {:?}",
            started.elapsed()
        );
    }
}

#[test]
fn sleep_is_not_available() {
    let entry = file("a", 1);
    for source in ["{sleep(100)}", "{sleep(100.0)}", "{sleep(0)}"] {
        let started = Instant::now();
        let error = render(source, &entry).unwrap_err().to_string();
        assert!(
            error.contains("sleep is not available"),
            "{source}: {error}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{source}");
    }
}

//! Viewers of plugins with real processes: the test viewers in Rust
//! (`test_plugin/viewers.rs`) and in Python, asked by the reader of lcmd-core.

// Not every test file uses all of it.
#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::Read as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lcmd_core::CancelToken;
use lcmd_core::plugin_viewer::read::{self, Failure, Input, Pixels, PluginPicture, Shown, Subject};
use lcmd_core::plugin_viewer::{PluginViewers, Provider};
use lcmd_core::plugins::{HostOptions, PluginHost};
use serde_json::{Value, json};
use support::{Fixture, Folder, VIEWER, folder};

struct World {
    viewers: PluginViewers,
    files: Folder,
    _fixture: Fixture,
}

impl World {
    fn new(python: bool, change: impl FnOnce(&mut HostOptions)) -> Option<Self> {
        let fixture = Fixture::new();
        if !fixture.viewer(python) {
            return None;
        }
        let mut options = fixture.options();
        options.times.pause = Duration::from_millis(1);
        options.times.pause_limit = Duration::from_millis(1);
        options.failure_limit = 1000;
        change(&mut options);
        let viewers = PluginViewers::new(None);
        viewers.set_enabled(
            Arc::new(PluginHost::new(options)),
            &BTreeSet::from([VIEWER.to_owned()]),
        );
        Some(Self {
            viewers,
            files: folder(),
            _fixture: fixture,
        })
    }

    fn rust() -> Self {
        Self::new(false, |_| {}).unwrap()
    }

    fn put(&self, name: &str, contents: &[u8]) -> Subject {
        let path = self.files.path.join(name);
        std::fs::write(&path, contents).unwrap();
        Subject {
            name: name.to_owned(),
            input: Input::File {
                path,
                tell_path: false,
            },
        }
    }

    fn provider(&self, name: &str) -> Provider {
        self.viewers.matching(name, &[], &[]).remove(0)
    }

    fn picture_of(&self, subject: &Subject) -> Result<PluginPicture, Failure> {
        read::picture(
            &self.viewers,
            &self.provider(&subject.name),
            subject,
            Some(128),
            None,
            &CancelToken::default(),
        )
    }

    fn picture(&self, script: &Value) -> Result<PluginPicture, Failure> {
        self.picture_of(&self.put("a.raw", script.to_string().as_bytes()))
    }

    fn show(&self, name: &str, contents: &[u8]) -> Result<Shown, Failure> {
        let subject = self.put(name, contents);
        read::show(
            &self.viewers,
            &self.provider(name),
            &subject,
            &CancelToken::default(),
        )
    }

    fn script(&self, script: &Value) -> Result<Shown, Failure> {
        self.show("a.view", script.to_string().as_bytes())
    }
}

fn message<T>(result: Result<T, Failure>) -> String {
    match result {
        Err(Failure::Message(text)) => text,
        Err(Failure::Cancelled) => panic!("cancelled"),
        Ok(_) => panic!("no error"),
    }
}

fn rgba(picture: PluginPicture) -> Vec<u8> {
    match picture.pixels {
        Pixels::Rgba(pixels) => pixels.pixels,
        Pixels::Png(_) => panic!("a PNG"),
    }
}

fn text(shown: Shown) -> (String, usize, bool) {
    let Shown::Text { file, spans, cut } = shown else {
        panic!("no text");
    };
    let mut text = String::new();
    std::fs::File::open(&file)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    (text, spans.values().map(Vec::len).sum(), cut)
}

fn table(shown: Shown) -> (Vec<String>, Vec<Vec<String>>, bool) {
    let Shown::Table { columns, rows, cut } = shown else {
        panic!("no table");
    };
    (columns, rows, cut)
}

/// A script of a 2 × 2 picture.
fn raw(info: &Value, hex: &str) -> Value {
    let mut all = json!({"width": 2, "height": 2, "format": "rgba"});
    for (key, value) in info.as_object().unwrap() {
        all[key] = value.clone();
    }
    json!({"partials": [all], "hex": hex})
}

const PIXELS: &str = "01020304050607080910111213141516";

#[test]
fn the_helpers_answer_every_kind_of_content() {
    for python in [false, true] {
        let Some(world) = World::new(python, |_| {}) else {
            continue;
        };
        let picture = world
            .picture_of(&world.put("helper.raw", b"[3, 2]"))
            .unwrap();
        assert_eq!((picture.width, picture.height), (3, 2));
        assert_eq!(rgba(picture), [255, 0, 0, 255].repeat(6));
        let show = |name: &str| world.show(name, b"one three").unwrap();
        assert_eq!(
            text(show("helper.viewtext")),
            ("one\nthree\n".into(), 1, false)
        );
        let pairs = vec![
            vec!["one".to_owned(), "3".to_owned()],
            vec!["three".to_owned(), "5".to_owned()],
        ];
        assert_eq!(
            table(show("helper.viewrows")),
            (vec![], pairs.clone(), false)
        );
        let (columns, rows, _) = table(show("helper.viewtable"));
        assert_eq!(
            (columns, rows),
            (vec!["Word".into(), "Length".into()], pairs)
        );
        assert!(matches!(show("helper.viewmarkdown"), Shown::Markdown(_)));
    }
}

#[test]
fn a_picture_is_checked_against_what_is_stated() {
    let world = World::rust();
    // Padding between the rows is dropped, alpha is set when there is none.
    let padded = "0102030405060708aaaa09101112131415 16bbbb".replace(' ', "");
    let picture = world
        .picture(&raw(&json!({"stride": 10}), &padded))
        .unwrap();
    assert_eq!(
        rgba(picture),
        [1, 2, 3, 255, 5, 6, 7, 255, 9, 16, 17, 255, 19, 20, 21, 255]
    );
    let kept = world
        .picture(&raw(&json!({"alpha": true}), PIXELS))
        .unwrap();
    assert_eq!(rgba(kept)[3], 4);

    for (script, word) in [
        (raw(&json!({"width": 0}), PIXELS), "size it states"),
        (raw(&json!({"stride": 7}), PIXELS), "size it states"),
        (raw(&json!({}), &PIXELS[2..]), "size it states"),
        (raw(&json!({}), &format!("{PIXELS}00")), "size it states"),
        (raw(&json!({"width": 40000}), PIXELS), "too large"),
        (
            raw(&json!({"width": 20000, "height": 20000}), PIXELS),
            "too large",
        ),
        (raw(&json!({"stride": u64::MAX}), PIXELS), "too large"),
        (
            raw(&json!({"width": u64::MAX, "height": u64::MAX}), ""),
            "too large",
        ),
        (raw(&json!({"width": -1}), PIXELS), "cannot be used"),
        (raw(&json!({"format": "bmp"}), PIXELS), "cannot be used"),
        (raw(&json!({"format": "png"}), PIXELS), "size it states"),
        // Data without the numbers, two sets of numbers, nothing at all.
        (json!({"hex": PIXELS}), "cannot be used"),
        (json!({"partials": [{}, {}]}), "cannot be used"),
        (json!({}), "cannot be used"),
    ] {
        let found = message(world.picture(&script));
        assert!(
            found.contains(word) && found.contains("Test"),
            "{script}: {found}"
        );
    }
}

#[test]
fn a_png_must_have_the_stated_size() {
    let world = World::rust();
    let png = |width: u32, height: u32| {
        let hex: String = [
            b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".as_slice(),
            &width.to_be_bytes(),
            &height.to_be_bytes(),
        ]
        .concat()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        });
        json!({"partials": [{"width": 2, "height": 2, "format": "png"}], "hex": hex})
    };
    assert!(matches!(
        world.picture(&png(2, 2)).unwrap().pixels,
        Pixels::Png(_)
    ));
    assert!(message(world.picture(&png(30000, 30000))).contains("size it states"));
}

#[test]
fn the_orientation_left_to_lcmd() {
    let world = World::rust();
    let found = |info| world.picture(&raw(&info, PIXELS)).unwrap().orientation;
    assert_eq!(found(json!({})), 1);
    assert_eq!(found(json!({"orientation": 6})), 1);
    assert_eq!(found(json!({"oriented": false, "orientation": 6})), 6);
    assert_eq!(found(json!({"oriented": false, "orientation": 9})), 1);
    assert_eq!(found(json!({"oriented": false})), 1);
}

#[test]
fn only_what_the_manifest_lists_is_taken() {
    let world = World::rust();
    let part = |value: Value| json!({"partials": [value]});
    let shown = world.show(
        "a.narrow",
        part(json!({"as": "markdown"})).to_string().as_bytes(),
    );
    assert!(message(shown).contains("cannot be used"));
    for script in [
        json!({}),
        json!({"data": "x"}),
        part(json!({"rows": [["a"]]})),
        part(json!({"as": "picture"})),
        part(json!({"as": "html"})),
        part(json!({"as": "text", "columns": ["a"]})),
        part(json!({"as": "table"})),
        part(json!({"as": "table", "columns": []})),
        part(json!({"as": "table", "columns": vec!["c"; 65]})),
        json!({"partials": [{"as": "text"}, {"as": "rows"}]}),
        json!({"partials": [{"as": "text"}, {"rows": [["a"]]}]}),
        json!({"partials": [{"as": "rows"}, {"spans": []}]}),
        json!({"partials": [{"as": "rows"}], "data": "x"}),
    ] {
        let found = message(world.script(&script));
        assert!(found.contains("cannot be used"), "{script}: {found}");
    }
}

#[test]
fn contents_are_cut_at_the_limits() {
    let world = World::rust();
    // Cells: no control characters, not too long, rows as wide as the table.
    let (_, rows, cut) = table(
        world
            .script(&json!({"partials": [
                {"as": "table", "columns": ["a", "b"]},
                {"rows": [["x\u{1b}\ny", "z".repeat(5000), "more"], []]},
            ]}))
            .unwrap(),
    );
    assert!(!rows[0][0].chars().any(char::is_control));
    // The limit, and an ellipsis.
    assert_eq!(rows[0][1].chars().count(), 1025);
    assert_eq!(
        (rows[0].len(), &rows[1], cut),
        (2, &vec![String::new(); 2], false)
    );

    let huge = |columns: usize, count: usize| {
        let script = json!({
            "partials": [{"as": "table", "columns": vec!["c"; columns]}],
            "rows": [count, columns],
        });
        let (_, rows, cut) = table(world.script(&script).unwrap());
        (rows.len(), cut)
    };
    assert_eq!(huge(1, 25_000), (10_000, true));
    assert_eq!(huge(64, 5_000), (1_562, true));

    let (_, _, cut) = table(
        world
            .script(&json!({"partials": [{"as": "rows"}], "reply": {"more": true}}))
            .unwrap(),
    );
    assert!(cut);

    let spans: Vec<Value> = (0..1000).map(|_| json!([0, 0, 1, "string"])).collect();
    let mut partials = vec![json!({"as": "text"})];
    partials.extend((0..201).map(|_| json!({"spans": spans})));
    // Unknown kinds and empty spans are left out.
    partials.push(json!({"spans": [[1, 0, 1, "blink"], [1, 2, 2, "string"]]}));
    let (_, count, _) = text(world.script(&json!({"partials": partials})).unwrap());
    assert_eq!(count, 200_000);

    let script = json!({"partials": [{"as": "text"}], "fill": 70 * 1024 * 1024});
    let (found, _, cut) = text(world.script(&script).unwrap());
    assert_eq!((found.len(), cut), (64 * 1024 * 1024, true));

    let script = json!({"partials": [{"as": "markdown"}], "fill": 5 * 1024 * 1024});
    assert!(matches!(world.script(&script), Ok(Shown::Markdown(_))));
}

#[test]
fn crashes_errors_and_hangs_name_the_plugin() {
    for python in [false, true] {
        let Some(world) = World::new(python, |options| {
            options.times.reply = Duration::from_millis(500);
            options.times.cancel = Duration::from_millis(200);
        }) else {
            continue;
        };
        for then in ["crash", "fail", "hang"] {
            let found = message(world.picture(&json!({ "then": then })));
            assert!(found.contains("Test"), "{then}: {found}");
            assert!(!found.contains('\u{7}'), "{found}");
        }
        // The plugin starts again.
        world.picture(&raw(&json!({}), PIXELS)).unwrap();
    }
}

#[test]
fn a_time_limit_and_cancelling_end_a_request() {
    let world = World::rust();
    let subject = world.put("a.raw", json!({"then": "wait"}).to_string().as_bytes());
    let provider = world.provider("a.raw");
    let limited = read::picture(
        &world.viewers,
        &provider,
        &subject,
        None,
        Some(Duration::from_millis(100)),
        &CancelToken::default(),
    );
    assert!(message(limited).contains("too long"));

    let cancel = CancelToken::default();
    let begin = Instant::now();
    let canceller = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        })
    };
    let found = read::picture(&world.viewers, &provider, &subject, None, None, &cancel);
    assert_eq!(found.err(), Some(Failure::Cancelled));
    assert!(begin.elapsed() < Duration::from_secs(10));
    canceller.join().unwrap();
}

#[test]
fn many_pictures_at_once_and_contents_in_memory() {
    let world = World::rust();
    let script = raw(&json!({}), PIXELS).to_string();
    std::thread::scope(|scope| {
        for _ in 0..24 {
            scope.spawn(|| {
                // As a member of an archive or a remote file: no path.
                let subject = Subject {
                    name: "a.raw".into(),
                    input: Input::Bytes(script.clone().into_bytes().into()),
                };
                let picture = world.picture_of(&subject).unwrap();
                assert_eq!((picture.width, picture.height), (2, 2));
            });
        }
    });
}

#[test]
fn a_plugin_that_is_off_is_not_asked() {
    let world = World::rust();
    let provider = world.provider("a.raw");
    let subject = world.put("a.raw", b"{}");
    assert_eq!(world.viewers.matching("b", b"NARR", &[]).len(), 1);
    world.viewers.clear();
    assert_eq!(world.viewers.matching("a.raw", &[], &[]), []);
    let found = read::picture(
        &world.viewers,
        &provider,
        &subject,
        None,
        None,
        &CancelToken::default(),
    );
    assert!(message(found).contains("turned off"));
}

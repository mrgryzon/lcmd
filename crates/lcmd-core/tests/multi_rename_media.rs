//! Multi-rename with photo, music and video details: placeholders, missing
//! values, unsafe tags, reading and caching.

#[path = "support/media_files.rs"]
mod media_files;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::rename::{MediaCache, RenamePipeline, RenamePlan, RenameSpec, read_media_batch};
use lcmd_core::script::{ScriptEngine, Template};
use lcmd_core::{Attrs, CancelToken, Entry, EntryKind, Location, Properties, VfsRegistry};
use media_files::{flac, jpeg};

fn entry(path: &Path) -> Entry {
    let metadata = std::fs::metadata(path).expect("fixture");
    Entry {
        name: path.file_name().unwrap_or_default().to_os_string(),
        location: Location::local(path),
        kind: if metadata.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::File
        },
        size: Some(metadata.len()),
        modified: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    }
}

struct Folder {
    dir: tempfile::TempDir,
    entries: Vec<Entry>,
}

fn folder(files: &[(&str, Vec<u8>)]) -> Folder {
    let dir = tempfile::tempdir().expect("tempdir");
    let entries = files
        .iter()
        .map(|(name, bytes)| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("write");
            entry(&path)
        })
        .collect();
    Folder { dir, entries }
}

fn song(comments: &[&str]) -> Vec<u8> {
    flac(comments)
}

fn pipeline(mask: &str) -> RenamePipeline {
    RenamePipeline::single(RenameSpec {
        mask: mask.into(),
        ..RenameSpec::default()
    })
}

fn script(source: &str) -> RenamePipeline {
    RenamePipeline {
        script: Some(source.into()),
        ..RenamePipeline::default()
    }
}

fn read(entries: &[Entry]) -> MediaCache {
    let mut cache = MediaCache::default();
    let missing = cache.missing(entries);
    cache.extend(read_media_batch(
        &missing,
        &CancelToken::default(),
        &AtomicUsize::new(0),
    ));
    cache
}

fn plan(entries: &[Entry], pipeline: &RenamePipeline) -> RenamePlan {
    let engine = ScriptEngine::new();
    let compiled = pipeline.compile(&engine).expect("compiles");
    let cache = read(entries);
    let registry = VfsRegistry::default();
    RenamePlan::build_compiled_media(entries, &compiled, &|l| registry.info(l), &cache)
}

/// The new names; `skip: reason` and `error: message` for the others.
fn names(entries: &[Entry], pipeline: &RenamePipeline) -> Vec<String> {
    plan(entries, pipeline)
        .items
        .iter()
        .map(|item| match (&item.error, &item.skipped) {
            (Some(error), _) => format!("error: {error}"),
            (None, Some(reason)) => format!("skip: {reason}"),
            (None, None) => item.new_name(),
        })
        .collect()
}

fn photo() -> Vec<u8> {
    jpeg(Some("2024:05:06 07:08:09"), "Lcmd Optics", "Test Cam 1")
}

fn tagged() -> Vec<u8> {
    song(&[
        "TITLE=Morning",
        "ARTIST=Someone",
        "ALBUM=Test album",
        "DATE=2021-03-04",
        "TRACKNUMBER=3",
        "TRACKTOTAL=12",
        "DISCNUMBER=1",
        "GENRE=Folk",
    ])
}

#[test]
fn photo_placeholders() {
    let f = folder(&[("IMG_1.jpg", photo())]);
    for (mask, expected) in [
        ("[=media.date_taken]", "2024-05-06 07.08.09.jpg"),
        ("[=media.date_taken:Y-M-D]", "2024-05-06.jpg"),
        (
            "[=media.date_taken:YYYY-MM-DD hh.mm.ss]",
            "2024-05-06 07.08.09.jpg",
        ),
        ("[=media.date_taken:YY]_[N]", "24_IMG_1.jpg"),
        ("[=media.date_taken:d t]", "2024-05-06 07.08.09.jpg"),
        ("[=media.date_taken:Y/M]/[N]", "2024/05/IMG_1.jpg"),
        ("[=media.camera_model]", "Test Cam 1.jpg"),
        ("[U][=media.camera_make]", "LCMD OPTICS.jpg"),
        ("[=media.width]x[=media.height:3]", "3x002.jpg"),
        ("[=media.camera_model:1-4]", "Test.jpg"),
        ("[=media.camera_model:-3-]", "m 1.jpg"),
        ("[=format(media.date_taken, \"%Y%m%d\")]", "20240506.jpg"),
    ] {
        // A new name with a folder is shown with the system's separator.
        let expected = expected.replace('/', std::path::MAIN_SEPARATOR_STR);
        assert_eq!(names(&f.entries, &pipeline(mask)), [expected], "{mask}");
    }
}

#[test]
fn music_placeholders() {
    let f = folder(&[("a.flac", tagged())]);
    for (mask, expected) in [
        ("[=media.track:2] - [=media.title]", "03 - Morning.flac"),
        (
            "[=media.artist] - [=media.album]",
            "Someone - Test album.flac",
        ),
        (
            "[=media.year]_[=media.genre]_[=media.disc]",
            "2021_Folk_1.flac",
        ),
        ("[=media.duration]", "0.02.flac"),
        ("[L][=media.title]", "morning.flac"),
        ("[=media.track]", "3.flac"),
        ("[=pad_left(media.track, 3, '0')]", "003.flac"),
        ("[=media.track + 100]", "103.flac"),
        ("[=media.title.to_upper()]", "MORNING.flac"),
    ] {
        assert_eq!(names(&f.entries, &pipeline(mask)), [expected], "{mask}");
    }
    assert_eq!(
        names(
            &f.entries,
            &script("`${media.artist} - ${media.title}.${ext}`")
        ),
        ["Someone - Morning.flac"]
    );
}

#[test]
fn a_file_without_the_value_keeps_its_name_and_the_others_are_renamed() {
    let f = folder(&[
        ("a.flac", tagged()),
        ("b.flac", song(&["ARTIST=Nobody"])),
        ("c.txt", b"text".to_vec()),
    ]);
    let pipeline = pipeline("[=media.title]");
    assert_eq!(
        names(&f.entries, &pipeline),
        [
            "Morning.flac",
            "skip: This file has no title",
            "skip: This file has no title"
        ]
    );
    let plan = plan(&f.entries, &pipeline);
    assert!(plan.is_valid(), "a skipped file does not block the rest");
    plan.execute().expect("rename");
    for name in ["Morning.flac", "b.flac", "c.txt"] {
        assert!(f.dir.path().join(name).exists(), "{name}");
    }
}

#[test]
fn fallbacks_and_expressions_without_a_value() {
    let f = folder(&[("b.flac", song(&["ARTIST=Nobody"]))]);
    for (mask, expected) in [
        ("[=media.title ?? \"untitled\"]", "untitled.flac"),
        ("[=media.track:2 ?? \"00\"]-[N]", "00-b.flac"),
        ("[=media.date_taken:Y ?? 'undated']", "undated.flac"),
        ("[=media.title ?? original]", "b.flac.flac"),
        ("x[=media.title ?? \"\"]y", "xy.flac"),
        ("[=media.title]", "skip: This file has no title"),
        ("[=media.title ]", "skip: This file has no title"),
        ("[=media.title.to_upper()]", "skip: This file has no title"),
        (
            "[=format(media.date_taken, \"%Y\")]",
            "skip: This file has no date taken",
        ),
        (
            "[=pad_left(media.track, 0)]",
            "skip: This file has no track number",
        ),
        (
            "[=let m = media; m.title]",
            "skip: The expression has no value for this file",
        ),
    ] {
        assert_eq!(names(&f.entries, &pipeline(mask)), [expected], "{mask}");
    }
    assert_eq!(
        names(&f.entries, &script("media.title")),
        ["skip: This file has no title"]
    );
    assert_eq!(names(&f.entries, &script("media.title ?? \"x\"")), ["x"]);
    // A script that decides for itself keeps the name.
    assert_eq!(
        names(
            &f.entries,
            &script("if media.year == () { () } else { \"y\" }")
        ),
        ["skip: This file has no year"]
    );
}

#[test]
fn a_wrong_placeholder_or_property_is_an_error() {
    let engine = ScriptEngine::new();
    for mask in [
        "[=media.title:2]",
        "[=media.track:x]",
        "[=media.date_taken:Q]",
        "[=media.track:2 ?? x]",
    ] {
        assert!(pipeline(mask).compile(&engine).is_err(), "{mask}");
    }
    let f = folder(&[("a.flac", tagged())]);
    assert!(names(&f.entries, &pipeline("[=media.titel]"))[0].starts_with("error:"));
}

#[test]
fn existing_masks_keep_their_meaning() {
    let engine = ScriptEngine::new();
    for mask in ["[media]", "[artist]", "[N][C]", "[=name]"] {
        let compiled = pipeline(mask).compile(&engine).expect(mask);
        assert!(!compiled.uses_media(), "{mask}");
    }
    let f = folder(&[("a.txt", b"x".to_vec())]);
    assert_eq!(names(&f.entries, &pipeline("[media]")), ["[media].txt"]);
}

#[test]
fn details_are_needed_only_when_used() {
    let engine = ScriptEngine::new();
    let uses = |pipeline: RenamePipeline| pipeline.compile(&engine).expect("compiles").uses_media();
    assert!(!uses(pipeline("[N]_[Y]")));
    assert!(!uses(script("name.to_upper()")));
    assert!(uses(pipeline("[=media.title]")));
    assert!(uses(pipeline("[=media.track + 1]")));
    assert!(uses(script("media.artist ?? name")));
    let extension = RenamePipeline::single(RenameSpec {
        extension_mask: Some("[=media.year]".into()),
        ..RenameSpec::default()
    });
    assert!(uses(extension));
}

/// Without the details read, nothing is renamed by guesswork.
#[test]
fn a_plan_built_without_reading_has_errors() {
    let f = folder(&[("a.flac", tagged())]);
    let engine = ScriptEngine::new();
    for pipeline in [pipeline("[=media.title ?? \"x\"]"), script("media.title")] {
        let compiled = pipeline.compile(&engine).expect("compiles");
        let plan = RenamePlan::build_compiled(&f.entries, &compiled);
        assert!(!plan.is_valid());
    }
}

/// A tag never moves a file into another folder or makes a bad name.
#[test]
fn unsafe_tags() {
    let huge = format!("TITLE={}", "a".repeat(10 * 1024 * 1024));
    let cases = [
        "TITLE=../../x",
        "TITLE=a/b",
        "TITLE=/etc/passwd",
        "TITLE=c\\d",
        "TITLE=..",
        "TITLE=a\0b\nc",
        "TITLE=  trailing dots ...  ",
        huge.as_str(),
    ];
    let files: Vec<(String, Vec<u8>)> = cases
        .iter()
        .enumerate()
        .map(|(index, comment)| (format!("{index}.flac"), song(&[comment])))
        .collect();
    let refs: Vec<(&str, Vec<u8>)> = files
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect();
    let f = folder(&refs);
    let pipeline = pipeline("[=media.title]");
    let plan = plan(&f.entries, &pipeline);
    let got = names(&f.entries, &pipeline);
    assert_eq!(
        got[..7],
        [
            "-..-x.flac",
            "a-b.flac",
            "-etc-passwd.flac",
            "c-d.flac",
            "skip: This file has no title",
            "a b c.flac",
            "trailing dots ....flac",
        ]
        .map(str::to_owned)[..]
    );
    // The huge tag: an error of the name (too long) or no value at all.
    assert!(
        got[7].starts_with("error:") || got[7].starts_with("skip:"),
        "{}",
        &got[7][..got[7].len().min(200)]
    );
    for item in &plan.items {
        assert_eq!(
            item.to.parent(),
            Some(f.dir.path()),
            "{:?}",
            item.to.file_name()
        );
    }
}

#[test]
fn folders_and_unreadable_files_say_why() {
    let f = folder(&[("a.flac", tagged())]);
    std::fs::create_dir(f.dir.path().join("sub")).expect("dir");
    let mut entries = f.entries.clone();
    entries.push(entry(&f.dir.path().join("sub")));
    let mut gone = f.entries[0].clone();
    gone.location = Location::local(f.dir.path().join("gone.flac"));
    gone.name = "gone.flac".into();
    entries.push(gone);
    let got = names(&entries, &pipeline("[=media.title]"));
    assert_eq!(got[0], "Morning.flac");
    assert_eq!(
        got[1],
        "skip: Folders have no photo, music or video details"
    );
    assert!(
        got[2].starts_with("skip: could not read the file"),
        "{}",
        got[2]
    );
}

#[test]
fn each_file_is_read_once_and_reading_can_be_cancelled() {
    let f = folder(&[("a.flac", tagged()), ("b.jpg", photo())]);
    let mut cache = MediaCache::default();
    let done = AtomicUsize::new(0);
    let missing = cache.missing(&f.entries);
    assert_eq!(missing.len(), 2);
    let cancelled = CancelToken::default();
    cancelled.cancel();
    assert_eq!(read_media_batch(&missing, &cancelled, &done).len(), 0);
    assert_eq!(done.load(Ordering::SeqCst), 0);
    cache.extend(read_media_batch(&missing, &CancelToken::default(), &done));
    assert_eq!(done.load(Ordering::SeqCst), 2);
    assert_eq!(cache.missing(&f.entries).len(), 0);
    // A file that changed is read again.
    let mut changed = f.entries.clone();
    changed[0].size = Some(1);
    assert_eq!(cache.missing(&changed).len(), 1);
    // Items elsewhere cannot be renamed: nothing is read for them.
    let mut remote = f.entries[0].clone();
    remote.location = Location::Remote {
        uri: "sftp://host/a.flac".into(),
    };
    assert_eq!(cache.missing(&[remote]).len(), 0);
}

#[test]
fn other_templates_say_that_media_is_not_available() {
    let engine = ScriptEngine::new();
    let error = Template::compile(&engine, "{media.artist}").expect_err("no media here");
    assert!(
        error
            .to_string()
            .contains("is only available in Multi-rename"),
        "{error}"
    );
}

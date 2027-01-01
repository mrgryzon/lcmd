#![allow(clippy::assert_is_empty)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use proptest::prelude::*;
use tempfile::tempdir;

use super::*;
use crate::jobs::{ConflictPolicy, JobEvent, JobManager, JobState};
use crate::{BasicPlatform, VfsRegistry};

fn manager(policy: ConflictPolicy) -> JobManager {
    let mut manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    manager.set_conflict_policy(policy);
    manager
}

fn run(manager: &JobManager, operation: impl Operation + 'static) -> Outcome {
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = events.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            return outcome;
        }
    }
}

fn content(length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| u8::try_from((index * 7 + index / 251) % 256).unwrap())
        .collect()
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Everything below `root`, relative, sorted.
fn tree(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            out.push(path.strip_prefix(root).unwrap().to_path_buf());
        }
    }
    out.sort();
    out
}

fn encode(
    manager: &JobManager,
    sources: &[PathBuf],
    target: &Path,
    options: EncodeOptions,
) -> Outcome {
    run(
        manager,
        EncodeFiles::new(
            sources.iter().map(Location::local).collect(),
            Location::local(target),
            options,
        ),
    )
}

fn decode_files(manager: &JobManager, inputs: &[PathBuf], target: &Path) -> Outcome {
    let mut inputs: Vec<Location> = inputs.iter().map(Location::local).collect();
    decode_order(&mut inputs);
    run(manager, DecodeFiles::new(inputs, Location::local(target)))
}

fn options(format: Format, split: SplitBy) -> EncodeOptions {
    EncodeOptions {
        format,
        line_length: format.line_length(Some(format.default_line_length())),
        split,
    }
}

fn errors(outcome: &Outcome) -> Vec<String> {
    match outcome {
        Outcome::Partial { errors, .. } => errors
            .iter()
            .map(|error| error.message.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

// ----------------------------------------------------------------------------
// Names

#[test]
fn header_names_are_checked_like_archive_members() {
    let good = [
        ("a.txt", "a.txt"),
        ("  spaced name.txt\t", "spaced name.txt"),
        ("./a.txt", "a.txt"),
        ("Ωmega €.bin", "Ωmega €.bin"),
        ("CON", "CON"),
    ];
    for (raw, name) in good {
        assert_eq!(
            checked_file_name(raw, false),
            Ok(name.to_owned()),
            "{raw:?}"
        );
    }
    // A plain name elsewhere; on Windows the check of the extraction code
    // refuses the colon whatever the flag says.
    let checked = checked_file_name("re: notes.txt", false);
    if cfg!(windows) {
        assert!(checked.is_err());
    } else {
        assert_eq!(checked, Ok("re: notes.txt".to_owned()));
    }
    let bad = [
        ("", NameRefusal::Empty),
        ("   ", NameRefusal::Empty),
        ("..", NameRefusal::Path),
        (".", NameRefusal::Path),
        ("../x", NameRefusal::Path),
        ("..\\x", NameRefusal::Path),
        ("a/../../x", NameRefusal::Path),
        ("/etc/x", NameRefusal::Path),
        ("\\\\server\\share\\x", NameRefusal::Path),
        ("C:\\x", NameRefusal::Path),
        ("C:x", NameRefusal::Path),
        ("c:", NameRefusal::Path),
        ("dir/x", NameRefusal::Path),
        ("dir\\x", NameRefusal::Path),
        ("x/", NameRefusal::Path),
        ("a\0b", NameRefusal::Control),
        ("a\nb", NameRefusal::Control),
        ("a\rb", NameRefusal::Control),
        ("a\u{1b}[31mb", NameRefusal::Control),
    ];
    for (raw, refusal) in bad {
        for windows in [false, true] {
            assert_eq!(checked_file_name(raw, windows), Err(refusal), "{raw:?}");
        }
    }
    for raw in [
        "CON",
        "nul.txt",
        "com1",
        "LPT9.log",
        "a<b",
        "a?b",
        "a|b",
        "trailing.",
    ] {
        assert_eq!(
            checked_file_name(raw, true),
            Err(NameRefusal::Reserved),
            "{raw:?}"
        );
    }
    assert_eq!(
        checked_file_name(&"x".repeat(256), false),
        Err(NameRefusal::TooLong)
    );
    assert!(checked_file_name(&"x".repeat(255), false).is_ok());
    for refusal in [
        NameRefusal::Empty,
        NameRefusal::Control,
        NameRefusal::Path,
        NameRefusal::Reserved,
        NameRefusal::TooLong,
    ] {
        assert!(!refusal.describe().is_empty());
    }
}

#[test]
fn names_without_a_header() {
    for (input, name) in [
        ("photo.jpg.b64", "photo.jpg"),
        ("photo.jpg.b64.001", "photo.jpg"),
        ("photo.jpg.B64", "photo.jpg"),
        ("data.txt", "data"),
        ("data", "data.decoded"),
        ("archive.zip", "archive.zip.decoded"),
        (".b64", ".b64.decoded"),
    ] {
        assert_eq!(fallback_name(input), name, "{input}");
    }
    assert_eq!(header_name("a\nb\u{0}c"), "a_b_c");
    assert_eq!(encoded_name("a.zip", Format::Yenc), "a.zip.yenc");
    assert_eq!(message_name(&["a.pdf".to_owned()]), "a.pdf.eml");
    assert_eq!(
        message_name(&["a".to_owned(), "b".to_owned()]),
        "attachments.eml"
    );
    let names = ["a".to_owned(), "b".to_owned()];
    assert_eq!(
        EncodeFiles::output_names(&names, &options(Format::Uue, SplitBy::Lines(5))),
        ["a.uue.001", "b.uue.001"]
    );
    assert_eq!(
        EncodeFiles::output_names(&names, &options(Format::Mime, SplitBy::None)),
        ["attachments.eml"]
    );
}

#[test]
fn encode_options_from_the_dialog() {
    let mut config = EncodeConfig::default();
    assert_eq!(config.options().line_length, Some(76));
    assert_eq!(config.options().split, SplitBy::None);
    config.wrap = false;
    assert_eq!(config.options().line_length, None);
    config.format = Format::Mime;
    config.line_length = 200;
    assert_eq!(config.options().line_length, Some(76));
    config.format = Format::Uue;
    assert_eq!(config.options().line_length, Some(61));
    config.split = true;
    config.split_amount = 3;
    config.split_unit = SplitUnit::MiB;
    assert_eq!(config.options().split, SplitBy::Bytes(3 << 20));
    config.split_unit = SplitUnit::Lines;
    assert_eq!(config.options().split, SplitBy::Lines(3));
    config.split_amount = 0;
    assert_eq!(config.options().split, SplitBy::None);
    let text = toml::to_string(&config).unwrap();
    assert_eq!(toml::from_str::<EncodeConfig>(&text).unwrap(), config);
    let read: EncodeConfig =
        toml::from_str("format = 'yenc'\nsplit_unit = 'what'\nunknown = 1\n").unwrap();
    assert_eq!(read.format, Format::Yenc);
    assert_eq!(read.split_unit, SplitUnit::KiB);
    assert_eq!(read.line_length, 76);
    let read: EncodeConfig = toml::from_str("format = 'binhex'\n").unwrap();
    assert_eq!(read.format, Format::Base64);
}

#[test]
fn inputs_are_read_in_name_order() {
    let mut inputs = vec![
        Location::local("/x/a.b64.003"),
        Location::local("/x/a.b64.001"),
        Location::local("/x/a.b64.002"),
    ];
    decode_order(&mut inputs);
    assert_eq!(inputs[0], Location::local("/x/a.b64.001"));
    assert_eq!(inputs[2], Location::local("/x/a.b64.003"));
}

// ----------------------------------------------------------------------------
// Jobs

#[test]
fn every_format_round_trips_through_the_jobs() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let source = dir.path().join("data.bin");
    let data = content(20_000);
    fs::write(&source, &data).unwrap();
    for format in Format::ALL {
        for split in [SplitBy::None, SplitBy::Bytes(4096), SplitBy::Lines(50)] {
            let encoded = dir.path().join(format!("enc-{}-{split:?}", format.label()));
            let decoded = dir.path().join(format!("dec-{}-{split:?}", format.label()));
            fs::create_dir(&encoded).unwrap();
            fs::create_dir(&decoded).unwrap();
            let outcome = encode(
                &manager,
                std::slice::from_ref(&source),
                &encoded,
                options(format, split),
            );
            assert_eq!(outcome, Outcome::Ok, "{format:?} {split:?}");
            let parts = names_in(&encoded);
            match split {
                SplitBy::None => {
                    let expected = if format == Format::Mime {
                        "data.bin.eml".to_owned()
                    } else {
                        format!("data.bin.{}", format.extension())
                    };
                    assert_eq!(parts, [expected]);
                }
                SplitBy::Bytes(limit) => {
                    assert!(parts.len() > 1, "{format:?}: {parts:?}");
                    if format != Format::Yenc {
                        for part in &parts {
                            assert!(fs::metadata(encoded.join(part)).unwrap().len() <= limit);
                        }
                    }
                }
                SplitBy::Lines(_) => assert!(parts.len() > 1, "{format:?}: {parts:?}"),
            }
            let inputs: Vec<PathBuf> = parts.iter().rev().map(|part| encoded.join(part)).collect();
            let outcome = decode_files(&manager, &inputs, &decoded);
            assert_eq!(outcome, Outcome::Ok, "{format:?} {split:?}");
            assert_eq!(names_in(&decoded), ["data.bin"], "{format:?} {split:?}");
            assert_eq!(
                fs::read(decoded.join("data.bin")).unwrap(),
                data,
                "{format:?} {split:?}"
            );
        }
    }
}

#[test]
fn base64_split_in_three_parts() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let source = dir.path().join("photo.jpg");
    let data = content(5000);
    fs::write(&source, &data).unwrap();
    let encoded = dir.path().join("enc");
    let decoded = dir.path().join("dec");
    fs::create_dir(&encoded).unwrap();
    fs::create_dir(&decoded).unwrap();
    // 5000 bytes are 6668 characters: 88 lines, 30 a part.
    let outcome = encode(
        &manager,
        &[source],
        &encoded,
        options(Format::Base64, SplitBy::Lines(30)),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        names_in(&encoded),
        [
            "photo.jpg.b64.001",
            "photo.jpg.b64.002",
            "photo.jpg.b64.003"
        ]
    );
    let inputs: Vec<PathBuf> = names_in(&encoded)
        .iter()
        .map(|name| encoded.join(name))
        .collect();
    assert_eq!(decode_files(&manager, &inputs, &decoded), Outcome::Ok);
    assert_eq!(fs::read(decoded.join("photo.jpg")).unwrap(), data);
}

#[test]
fn unwrapped_base64_is_split_by_size() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let source = dir.path().join("a");
    let data = content(10_000);
    fs::write(&source, &data).unwrap();
    let encoded = dir.path().join("enc");
    fs::create_dir(&encoded).unwrap();
    let options = EncodeOptions {
        format: Format::Base64,
        line_length: None,
        split: SplitBy::Bytes(5000),
    };
    assert_eq!(encode(&manager, &[source], &encoded, options), Outcome::Ok);
    let parts = names_in(&encoded);
    assert_eq!(parts.len(), 3);
    assert_eq!(fs::metadata(encoded.join(&parts[0])).unwrap().len(), 5000);
    let decoded = dir.path().join("dec");
    fs::create_dir(&decoded).unwrap();
    let inputs: Vec<PathBuf> = parts.iter().map(|name| encoded.join(name)).collect();
    assert_eq!(decode_files(&manager, &inputs, &decoded), Outcome::Ok);
    // `a.b64.001` without the part number and the extension.
    assert_eq!(names_in(&decoded), ["a"]);
    assert_eq!(fs::read(decoded.join("a")).unwrap(), data);
}

#[test]
fn several_files_become_one_message() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let first = dir.path().join("first.txt");
    let second = dir.path().join("zweite Datei €.bin");
    fs::write(&first, b"first").unwrap();
    fs::write(&second, content(3000)).unwrap();
    let encoded = dir.path().join("enc");
    let decoded = dir.path().join("dec");
    fs::create_dir(&encoded).unwrap();
    fs::create_dir(&decoded).unwrap();
    let outcome = encode(
        &manager,
        &[first, second],
        &encoded,
        options(Format::Mime, SplitBy::None),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names_in(&encoded), ["attachments.eml"]);
    let outcome = decode_files(&manager, &[encoded.join("attachments.eml")], &decoded);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names_in(&decoded), ["first.txt", "zweite Datei €.bin"]);
    assert_eq!(
        fs::read(decoded.join("zweite Datei €.bin")).unwrap(),
        content(3000)
    );
}

#[test]
fn several_files_each_get_their_own_encoding() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let sources = [dir.path().join("a"), dir.path().join("b")];
    for source in &sources {
        fs::write(source, b"data").unwrap();
    }
    let encoded = dir.path().join("enc");
    fs::create_dir(&encoded).unwrap();
    let outcome = encode(
        &manager,
        &sources,
        &encoded,
        options(Format::Uue, SplitBy::None),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names_in(&encoded), ["a.uue", "b.uue"]);
    // Both decoded from one input.
    let joined = dir.path().join("both.txt");
    let mut text = fs::read(encoded.join("a.uue")).unwrap();
    text.extend(fs::read(encoded.join("b.uue")).unwrap());
    fs::write(&joined, text).unwrap();
    let decoded = dir.path().join("dec");
    fs::create_dir(&decoded).unwrap();
    assert_eq!(decode_files(&manager, &[joined], &decoded), Outcome::Ok);
    assert_eq!(names_in(&decoded), ["a", "b"]);
}

/// Inputs that name a file `name`, in each format with a header: MIME,
/// UUE, `begin-base64`, yEnc (the last three only for names without line
/// breaks or NUL, which fit only into a MIME header, percent-encoded).
fn hostile_inputs(name: &str, data: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    use lcmd_formats::coding::{Base64Encoder, MimeEncoder, UuAlphabet, UuEncoder, YencEncoder};
    let mut mime = Vec::new();
    let mut encoder = MimeEncoder::new(76);
    encoder.begin(&mut mime).unwrap();
    encoder.begin_file(name, &mut mime).unwrap();
    encoder.data(data, &mut mime).unwrap();
    encoder.finish(&mut mime).unwrap();
    let mut inputs = vec![("mime", mime)];
    if name.contains(['\0', '\n', '\r']) {
        return inputs;
    }
    let mut uue = Vec::new();
    let mut encoder = UuEncoder::new(UuAlphabet::Uu);
    encoder.begin(name, &mut uue).unwrap();
    encoder.data(data, &mut uue).unwrap();
    encoder.finish(&mut uue).unwrap();
    let mut base64 = format!("begin-base64 644 {name}\n").into_bytes();
    let mut encoder = Base64Encoder::new(Some(76), b"\n");
    encoder.data(data, &mut base64).unwrap();
    encoder.finish(&mut base64).unwrap();
    base64.extend_from_slice(b"====\n");
    let mut yenc = Vec::new();
    let mut encoder = YencEncoder::new(name, data.len() as u64, 128, None);
    encoder.data(data, &mut yenc).unwrap();
    encoder.finish(&mut yenc).unwrap();
    inputs.extend([("uue", uue), ("base64", base64), ("yenc", yenc)]);
    inputs
}

#[test]
fn hostile_names_never_write_outside_the_target_folder() {
    let manager = manager(ConflictPolicy::Overwrite);
    let dir = tempdir().unwrap();
    let root = dir.path().join("root");
    let inputs = root.join("inputs");
    let target = root.join("target").join("deeper");
    fs::create_dir_all(&inputs).unwrap();
    fs::create_dir_all(&target).unwrap();
    let absolute = root.join("absolute.txt");
    let hostile = [
        "../x".to_owned(),
        "../../escaped.txt".to_owned(),
        "..\\x".to_owned(),
        absolute.display().to_string(),
        "/etc/x".to_owned(),
        "C:\\x".to_owned(),
        "C:x".to_owned(),
        "dir/inner.txt".to_owned(),
        "..".to_owned(),
        "a\0b".to_owned(),
        "a\nb".to_owned(),
        "a\rb".to_owned(),
        if cfg!(windows) { "CON" } else { "a\u{7}b" }.to_owned(),
    ];
    for name in &hostile {
        for (kind, text) in hostile_inputs(name, b"evil") {
            let input = inputs.join(format!("{kind}.txt"));
            fs::write(&input, &text).unwrap();
            let outcome = decode_files(&manager, std::slice::from_ref(&input), &target);
            let messages = errors(&outcome);
            assert_eq!(messages.len(), 1, "{name:?} {kind}: {outcome:?}");
            assert_eq!(
                tree(&root),
                [
                    PathBuf::from("inputs"),
                    PathBuf::from(format!("inputs/{kind}.txt")),
                    PathBuf::from("target"),
                    PathBuf::from("target/deeper"),
                ],
                "{name:?} {kind}"
            );
            fs::remove_file(&input).unwrap();
        }
    }
    assert!(!absolute.exists());
}

#[test]
fn a_hostile_name_does_not_lose_the_good_files() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    let input = dir.path().join("mixed.txt");
    let mut text = Vec::new();
    for name in ["good one.txt", "../evil.txt", "good two.txt"] {
        let (kind, uue) = hostile_inputs(name, name.as_bytes()).remove(1);
        assert_eq!(kind, "uue");
        text.extend(uue);
    }
    fs::write(&input, text).unwrap();
    let outcome = decode_files(&manager, &[input], &target);
    let messages = errors(&outcome);
    assert_eq!(messages.len(), 1, "{outcome:?}");
    assert!(messages[0].contains("../evil.txt"), "{messages:?}");
    assert_eq!(names_in(&target), ["good one.txt", "good two.txt"]);
    assert!(!dir.path().join("evil.txt").exists());
}

#[test]
fn damaged_input_is_reported_and_kept() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    fs::write(&source, content(3000)).unwrap();
    let encoded = dir.path().join("enc");
    let decoded = dir.path().join("dec");
    fs::create_dir(&encoded).unwrap();
    fs::create_dir(&decoded).unwrap();
    assert_eq!(
        encode(
            &manager,
            &[source],
            &encoded,
            options(Format::Yenc, SplitBy::None)
        ),
        Outcome::Ok
    );
    let path = encoded.join("f.bin.yenc");
    let mut text = fs::read(&path).unwrap();
    // A byte of the first data line becomes another plain character.
    let index = text.iter().position(|&byte| byte == b'\n').unwrap() + 10;
    text[index] = if text[index] == b'A' { b'B' } else { b'A' };
    fs::write(&path, &text).unwrap();
    let outcome = decode_files(&manager, std::slice::from_ref(&path), &decoded);
    let messages = errors(&outcome);
    assert_eq!(messages.len(), 1, "{outcome:?}");
    assert!(messages[0].contains("f.bin"), "{messages:?}");
    assert!(!messages[0].contains("was kept"), "{messages:?}");
    assert_eq!(fs::read(decoded.join("f.bin")).unwrap().len(), 3000);

    // A file that is there stays, though the answer was to replace it.
    fs::write(decoded.join("f.bin"), "good").unwrap();
    let outcome = decode_files(&self::manager(ConflictPolicy::Overwrite), &[path], &decoded);
    let messages = errors(&outcome);
    assert_eq!(messages.len(), 1, "{outcome:?}");
    assert!(
        messages[0].contains("The existing file was kept"),
        "{messages:?}"
    );
    assert_eq!(fs::read(decoded.join("f.bin")).unwrap(), b"good");
    assert_eq!(names_in(&decoded), ["f.bin"]);
}

#[test]
fn nothing_encoded_or_a_line_too_long_fails() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    let input = dir.path().join("plain.txt");
    fs::write(&input, "just some text, nothing encoded\n").unwrap();
    assert!(matches!(
        decode_files(&manager, &[input], &target),
        Outcome::Failed(_)
    ));
    let input = dir.path().join("long.txt");
    let mut text = b"begin 644 ok.txt\n#0V%T\n`\nend\nbegin 644 cut.txt\n".to_vec();
    text.extend(std::iter::repeat_n(b'M', MAX_LINE + 1));
    fs::write(&input, text).unwrap();
    let outcome = decode_files(&manager, &[input], &target);
    let messages = errors(&outcome);
    // The file cut off, and the line.
    assert_eq!(messages.len(), 2, "{outcome:?}");
    assert_eq!(fs::read(target.join("ok.txt")).unwrap(), b"Cat");
}

#[test]
fn existing_names_follow_the_conflict_policy() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.txt");
    fs::write(&source, b"new").unwrap();
    let encoded = dir.path().join("enc");
    fs::create_dir(&encoded).unwrap();
    fs::write(encoded.join("f.txt.b64"), b"old").unwrap();
    let outcome = encode(
        &manager(ConflictPolicy::Skip),
        std::slice::from_ref(&source),
        &encoded,
        options(Format::Base64, SplitBy::None),
    );
    assert!(matches!(&outcome, Outcome::Partial { skipped, .. } if skipped.len() == 1));
    assert_eq!(fs::read(encoded.join("f.txt.b64")).unwrap(), b"old");
    let outcome = encode(
        &manager(ConflictPolicy::Overwrite),
        std::slice::from_ref(&source),
        &encoded,
        options(Format::Base64, SplitBy::None),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(encoded.join("f.txt.b64")).unwrap(), b"bmV3\n");

    let decoded = dir.path().join("dec");
    fs::create_dir(&decoded).unwrap();
    fs::write(decoded.join("f.txt"), b"old").unwrap();
    let outcome = decode_files(
        &manager(ConflictPolicy::Skip),
        &[encoded.join("f.txt.b64")],
        &decoded,
    );
    assert!(matches!(&outcome, Outcome::Partial { skipped, .. } if skipped.len() == 1));
    assert_eq!(fs::read(decoded.join("f.txt")).unwrap(), b"old");
    let outcome = decode_files(
        &manager(ConflictPolicy::Overwrite),
        &[encoded.join("f.txt.b64")],
        &decoded,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(decoded.join("f.txt")).unwrap(), b"new");
}

/// Runs `operation`, cancelling it as soon as `watch` is being written (under
/// its partial name).
struct CancelWhen<O> {
    operation: O,
    watch: PathBuf,
}

impl<O: Operation> Operation for CancelWhen<O> {
    fn kind(&self) -> JobKind {
        self.operation.kind()
    }
    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        self.operation.plan(ctx)
    }
    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let cancel = ctx.cancel.clone();
        let watch = self.watch.clone();
        let watcher = std::thread::spawn(move || {
            let partial = format!(
                ".{}.lcmd-part",
                watch.file_name().unwrap().to_string_lossy()
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while std::time::Instant::now() < deadline {
                let writing = fs::read_dir(watch.parent().unwrap()).is_ok_and(|entries| {
                    entries
                        .flatten()
                        .any(|entry| entry.file_name().to_string_lossy().starts_with(&partial))
                });
                if writing || watch.exists() {
                    cancel.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            cancel.cancel();
        });
        let outcome = self.operation.run(ctx);
        watcher.join().unwrap();
        outcome
    }
}

#[test]
fn cancelled_jobs_leave_no_partial_output() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let source = dir.path().join("big.bin");
    let data = content(8_000_000);
    fs::write(&source, &data).unwrap();
    let encoded = dir.path().join("enc");
    fs::create_dir(&encoded).unwrap();
    let outcome = run(
        &manager,
        CancelWhen {
            operation: EncodeFiles::new(
                vec![Location::local(&source)],
                Location::local(&encoded),
                options(Format::Base64, SplitBy::Bytes(1 << 20)),
            ),
            watch: encoded.join("big.bin.b64.002"),
        },
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(names_in(&encoded), Vec::<String>::new());

    // A whole encoded file whose decoding is cancelled.
    let text = dir.path().join("big.b64");
    let mut out = Vec::with_capacity(11_000_000);
    let mut base64 = lcmd_formats::coding::Base64Encoder::new(Some(76), b"\n");
    base64.data(&data, &mut out).unwrap();
    base64.finish(&mut out).unwrap();
    fs::write(&text, out).unwrap();
    let decoded = dir.path().join("dec");
    fs::create_dir(&decoded).unwrap();
    let outcome = run(
        &manager,
        CancelWhen {
            operation: DecodeFiles::new(vec![Location::local(&text)], Location::local(&decoded)),
            watch: decoded.join("big"),
        },
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(names_in(&decoded), Vec::<String>::new());
}

#[test]
fn folders_cannot_be_encoded_or_decoded() {
    let manager = manager(ConflictPolicy::Ask);
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    assert!(matches!(
        encode(
            &manager,
            std::slice::from_ref(&folder),
            dir.path(),
            options(Format::Base64, SplitBy::None)
        ),
        Outcome::Failed(_)
    ));
    assert!(matches!(
        decode_files(&manager, &[folder], dir.path()),
        Outcome::Failed(_)
    ));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Whatever a header says, an accepted name is one plain component.
    #[test]
    fn accepted_names_are_plain(
        raw in "[a-zA-Z0-9./\\\\: \\x00-\\x1f]{0,24}",
        windows in any::<bool>(),
    ) {
        if let Ok(name) = checked_file_name(&raw, windows) {
            prop_assert!(!name.is_empty());
            prop_assert!(!name.contains(['/', '\\', '\0']));
            prop_assert!(name != "." && name != "..");
            prop_assert!(!name.chars().any(char::is_control));
            let path = Path::new(&name);
            prop_assert_eq!(path.components().count(), 1);
            prop_assert!(matches!(
                path.components().next(),
                Some(std::path::Component::Normal(_))
            ));
        }
    }
}

/// Encoded and decoded files get no more rights than what they are made from.
#[cfg(unix)]
#[test]
fn encoding_and_decoding_keep_a_private_file_private() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let set_mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let private = dir.path().join("private");
    let open = dir.path().join("open");
    fs::write(&private, content(500)).unwrap();
    fs::write(&open, content(50)).unwrap();
    set_mode(&private, 0o700);
    set_mode(&open, 0o644);
    for (folder, format) in [("base64", Format::Base64), ("mime", Format::Mime)] {
        let encoded = dir.path().join(folder);
        fs::create_dir(&encoded).unwrap();
        let outcome = encode(
            &manager(ConflictPolicy::Ask),
            &[open.clone(), private.clone()],
            &encoded,
            options(format, SplitBy::None),
        );
        assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    }
    // One message holds both.
    let message = fs::read_dir(dir.path().join("mime"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(mode(&message), 0o600);
    assert_eq!(mode(&dir.path().join("base64/private.b64")), 0o600);
    assert_eq!(mode(&dir.path().join("base64/open.b64")) & 0o044, 0o044);

    let decoded = dir.path().join("decoded");
    fs::create_dir(&decoded).unwrap();
    let outcome = run(
        &manager(ConflictPolicy::Ask),
        DecodeFiles::new(vec![Location::local(&message)], Location::local(&decoded)),
    );
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(mode(&decoded.join("open")), 0o600);
    assert_eq!(mode(&decoded.join("private")), 0o600);
}

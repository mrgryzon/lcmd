//! Plugins through `lcmd_core::plugins`: property tests of the frame decoder and
//! the manifest, and the end of the programs a plugin started. The tests of the
//! host itself are in `lcmd-plugin/tests/host.rs`.

use lcmd_core::plugins::protocol::frame::{self, FrameError, FrameKind, MAX_DATA, MAX_MESSAGE};
use lcmd_core::plugins::protocol::{Manifest, Message};
use proptest::prelude::*;

/// A reader that fails the test when it is asked for more than a payload may
/// have, which is what the decoder allocates.
struct Bounded<'a>(&'a [u8]);

impl std::io::Read for Bounded<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        assert!(buffer.len() <= MAX_MESSAGE);
        self.0.read(buffer)
    }
}

/// Reads frames until the end or an error; checks the limits of each.
fn drain(bytes: &[u8]) -> usize {
    let mut reader = Bounded(bytes);
    let mut read = 0;
    while let Ok(Some(frame)) = frame::read_frame(&mut reader) {
        match frame.kind {
            FrameKind::Message => {
                assert!((1..=MAX_MESSAGE).contains(&frame.payload.len()));
                let _ = Message::from_bytes(&frame.payload);
            }
            FrameKind::Data => assert!((1..=MAX_DATA).contains(&frame.payload.len())),
            FrameKind::End => assert_eq!(frame.payload.len(), 0),
        }
        read += frame::HEADER_LEN + frame.payload.len();
        assert_eq!(read + reader.0.len(), bytes.len());
    }
    read
}

fn kinds() -> impl Strategy<Value = FrameKind> {
    prop_oneof![Just(FrameKind::Message), Just(FrameKind::Data)]
}

/// Something close to a message: the right words in any order.
fn almost_message() -> impl Strategy<Value = String> {
    let word = prop::sample::select(vec![
        "{",
        "}",
        "[",
        "]",
        ":",
        ",",
        "\"type\"",
        "\"request\"",
        "\"method\"",
        "\"params\"",
        "\"for\"",
        "\"result\"",
        "\"error\"",
        "\"code\"",
        "\"progress\"",
        "\"done\"",
        "\"credit\"",
        "\"bytes\"",
        "1",
        "-1",
        "1e999",
        "null",
        "4294967296",
        "\"\\ud800\"",
    ]);
    prop::collection::vec(word, 0..40).prop_map(|words| words.concat())
}

proptest! {
    #[test]
    fn any_bytes_are_frames_or_an_error(bytes in prop::collection::vec(any::<u8>(), 0..400)) {
        drain(&bytes);
    }

    #[test]
    fn any_header_is_checked_before_its_payload(
        length in any::<u32>(), kind in 0_u8..6, id in any::<u32>(),
    ) {
        let mut bytes = length.to_le_bytes().to_vec();
        bytes.push(kind);
        bytes.extend(id.to_le_bytes());
        let mut reader = Bounded(&bytes);
        let result = frame::read_frame(&mut reader);
        let allowed = match kind {
            1 => (1..=MAX_MESSAGE).contains(&(length as usize)),
            2 => (1..=MAX_DATA).contains(&(length as usize)),
            3 => length == 0,
            _ => false,
        };
        if !allowed {
            prop_assert!(matches!(result, Err(FrameError::BadHeader(_))));
        } else if kind == 3 {
            prop_assert_eq!(result.unwrap().unwrap().id, id);
        } else {
            prop_assert!(matches!(result, Err(FrameError::Truncated)));
        }
    }

    #[test]
    fn what_is_written_is_read_and_damage_is_survived(
        frames in prop::collection::vec(
            (kinds(), any::<u32>(), prop::collection::vec(any::<u8>(), 1..300)), 1..8),
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..4),
        cut in any::<prop::sample::Index>(),
    ) {
        let mut bytes = Vec::new();
        for (kind, id, payload) in &frames {
            frame::write_frame(&mut bytes, *kind, *id, payload).unwrap();
        }
        let mut reader = Bounded(&bytes);
        for (kind, id, payload) in &frames {
            let read = frame::read_frame(&mut reader).unwrap().unwrap();
            prop_assert_eq!((&read.kind, &read.id, &read.payload), (kind, id, payload));
        }
        prop_assert!(frame::read_frame(&mut reader).unwrap().is_none());
        for (index, value) in flips {
            let at = index.index(bytes.len());
            bytes[at] ^= value;
        }
        bytes.truncate(cut.index(bytes.len() + 1));
        drain(&bytes);
    }

    #[test]
    fn almost_messages_never_panic(text in almost_message()) {
        if let Ok(message) = Message::from_bytes(text.as_bytes()) {
            let bytes = message.to_bytes().unwrap();
            prop_assert_eq!(Message::from_bytes(&bytes).unwrap(), message);
        }
    }

    #[test]
    fn a_program_never_leaves_its_folder(file in "[a-z./\\\\: ]{0,12}") {
        let text = format!(
            "id = 'x'\nname = 'x'\nversion = '1'\nprotocol = 1\n[program]\nfile = '{file}'"
        );
        if let Ok(manifest) = Manifest::parse(text.as_bytes()) {
            let path = std::path::Path::new(&manifest.program().unwrap().file).to_path_buf();
            prop_assert!(path.components().all(|part| matches!(part, std::path::Component::Normal(_))));
            prop_assert!(!file.contains(['\\', ':']));
        }
    }

    #[test]
    fn any_text_is_a_manifest_or_an_error(text in "\\PC{0,200}") {
        let _ = Manifest::parse(text.as_bytes());
    }
}

/// A plugin in Python whose child ignores the end of its streams: it has to be
/// ended with the plugin, when that crashes and when lcmd stops it.
#[cfg(target_os = "linux")]
#[test]
fn programs_a_plugin_started_end_with_it() {
    use lcmd_core::CancelToken;
    use lcmd_core::plugins::{Origin, PluginFolder, PluginHost, host_options};
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("SKIPPED: python3 is not installed");
        return;
    }
    let runs = |pid: u64| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| !stat.rsplit_once(") ").unwrap().1.starts_with(['Z', 'X']))
    };
    let gone = |pid: u64| {
        let begin = Instant::now();
        while runs(pid) {
            assert!(
                begin.elapsed() < Duration::from_secs(20),
                "{pid} still runs"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("test.python");
    std::fs::create_dir(&folder).unwrap();
    for (name, text) in [
        (
            "plugin.toml",
            "id = \"test.python\"\nname = \"Test\"\nversion = \"1.0\"\nprotocol = 1\n\
             [program]\ninterpreter = \"python3\"\nfile = \"test_plugin.py\"\n\
             [[provides]]\nkind = \"archive\"\ntype = \"box\"\nlabel = \"Box\"\n\
             suffixes = [\".box\"]\n[[provides]]\nkind = \"metadata\"\nid = \"facts\"\n\
             name = \"Facts\"\nall = true\nfields = [{ id = \"text\", label = \"Text\", type = \"text\" }]\n\
             [[provides]]\nkind = \"filesystem\"\nscheme = \"own\"\nlabel = \"Own\"\n",
        ),
        (
            "test_plugin.py",
            include_str!("../../lcmd-plugin/tests/python/test_plugin.py"),
        ),
        (
            "lcmd_plugin.py",
            include_str!("../../../plugins/python/lcmd_plugin.py"),
        ),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
    let mut options = host_options("en");
    options.folders = vec![PluginFolder {
        path: dir.path().to_path_buf(),
        origin: Origin::User,
    }];
    let host = PluginHost::new(options);
    let child =
        |params: Value| host.call("test.python", "test.child", params, &CancelToken::default());

    let error = child(json!({"crash": true})).unwrap_err();
    let pid = error.output.trim().strip_prefix("child ").unwrap();
    gone(pid.parse().unwrap());

    let pid = child(json!({})).unwrap().as_u64().unwrap();
    assert!(runs(pid));
    host.shutdown();
    gone(pid);
}

//! Corruption tests of the reader for e-mail messages: messages with all it knows,
//! flipped, cut and repeated, stored plain and compressed, and hostile ones (deep
//! multiparts, many boundaries, endless encoded words), are listed and read whole with
//! a cap on the memory allocated at the same time and on the time taken. A case fails
//! on a panic, on an allocation beyond the cap (the test process aborts with "memory
//! allocation of N bytes failed"), on running too long, or when a member that was
//! listed does not read as many bytes. Messages saved by Outlook are treated the same
//! way, with the messages attached to them.
//!
//! `LCMD_CORRUPTION_CASES=N` runs more cases than the default.

#[path = "support/outlook_builder.rs"]
mod outlook_builder;

use std::alloc::System;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cap::Cap;
use lcmd_formats::archive::ArchiveVfs;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Location, Vfs, VfsError};
use outlook_builder::{Mapi, Node};
use proptest::prelude::*;

/// Most bytes that may be allocated at the same time while a case runs, beyond those of
/// the decompressors.
const MAX_BYTES: usize = 32 << 20;
/// The longest a case may take.
const MAX_SECONDS: u64 = 60;

#[global_allocator]
static ALLOCATOR: Cap<System> = Cap::new(System, usize::MAX);

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bounded<T>(body: impl FnOnce() -> T) -> T {
    let base = ALLOCATOR.allocated();
    ALLOCATOR.set_limit(base + MAX_BYTES).unwrap();
    let started = Instant::now();
    let result = body();
    ALLOCATOR.set_limit(usize::MAX).unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(MAX_SECONDS),
        "took {elapsed:?}"
    );
    result
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lcmd-message-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Lists the message `path` and reads every member; the names, if it is one.
fn open(path: &Path) -> Result<Vec<String>, VfsError> {
    let vfs = ArchiveVfs::default();
    let at = |inner: &str| Location::Archive {
        container: Box::new(Location::local(path)),
        inner: ArchivePath(inner.into()),
    };
    let mut entries = Vec::new();
    vfs.read_dir(&at(""), &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })?;
    let mut names = Vec::new();
    for entry in entries {
        let mut reader = vfs.open_read(&entry.location)?;
        let read = std::io::copy(&mut reader, &mut std::io::sink()).unwrap();
        assert_eq!(Some(read), entry.size, "{}", entry.location);
        names.push(entry.name.to_string_lossy().into_owned());
    }
    Ok(names)
}

/// How many bytes were written.
struct Count(u64);

impl Write for Count {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0 += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// [`open`] for a message saved by Outlook and those attached to it, up to `depth` in
/// each other. A member may say before its last byte that its end is missing.
fn open_outlook(container: &Location, depth: usize) -> Result<Vec<String>, VfsError> {
    let vfs = ArchiveVfs::default();
    let root = Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath("".into()),
    };
    let mut entries = Vec::new();
    vfs.read_dir(&root, &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })?;
    let mut names = Vec::new();
    for entry in entries {
        let Ok(mut reader) = vfs.open_read(&entry.location) else {
            assert_eq!(entry.size, Some(0), "{}", entry.location);
            names.push(entry.name.to_string_lossy().into_owned());
            continue;
        };
        let mut count = Count(0);
        if let Err(error) = std::io::copy(&mut reader, &mut count) {
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
            count.0 += 1;
        }
        assert_eq!(Some(count.0), entry.size, "{}", entry.location);
        let name = entry.name.to_string_lossy().into_owned();
        if depth > 0 && Path::new(&name).extension() == Some("msg".as_ref()) {
            let _ = open_outlook(&entry.location, depth - 1);
        }
        names.push(name);
    }
    Ok(names)
}

const MESSAGE: &[u8] = b"Received: from a by b\r\n\
Subject: =?iso-2022-jp?b?GyRCRnxLXBsoQg==?= =?utf-8?q?=C3?=\r\n =?utf-8?q?=A4?= \xfc\r\n\
Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/alternative; boundary=inner\r\n\
\r\n\
--inner\r\n\
Content-Type: text/plain; charset=shift_jis\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
k/qWe5P6lnuT+pZ7\r\n\
--inner\r\n\
Content-Type: text/html\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
<!-- x --><meta http-equiv=3Dx content=3D\"text/html; charset=3Dkoi8-r\">=F0=\r\n=D2 \r\n\
--inner--\r\n\
--outer\r\n\
Content-Type: image/png; name*0*=utf-8''%C5; name*1*=%BC.png\r\n\
Content-Disposition: attachment\r\n\
\r\n\
\x89PNG\0\r\n\n\
--outer\r\n\
Content-Type: message/rfc822\r\n\
\r\n\
Subject: inner\r\n\
\r\n\
--outer--\r\n";

fn stored(kind: usize, message: &[u8]) -> Vec<u8> {
    match kind {
        0 => message.to_vec(),
        1 => {
            let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            out.write_all(message).unwrap();
            out.finish().unwrap()
        }
        2 => zstd::encode_all(message, 1).unwrap(),
        _ => {
            let mut out = b"Dovecot-LZ4\x0d\x2a\x9b\xc5\0\x01\0\0".to_vec();
            for chunk in message.chunks(14) {
                out.extend(u32::try_from(chunk.len() + 1).unwrap().to_be_bytes());
                out.push(u8::try_from(chunk.len()).unwrap() << 4);
                out.extend(chunk);
            }
            out
        }
    }
}

fn cases() -> u32 {
    std::env::var("LCMD_CORRUPTION_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(300)
}

#[test]
fn the_message_is_read_as_it_is_stored() {
    let _serial = serial();
    let folder = Folder::new("whole");
    for kind in 0..4 {
        let path = folder.0.join("a.eml");
        std::fs::write(&path, stored(kind, MESSAGE)).unwrap();
        let mut names = open(&path).unwrap();
        names.sort();
        assert_eq!(
            names,
            [
                "headers.txt",
                "inner.eml",
                "message.html",
                "message.txt",
                "ż.png"
            ]
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), ..ProptestConfig::default() })]

    #[test]
    fn damaged_messages_fail_cleanly(
        kind in 0_usize..4,
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
        moved in prop::option::of((any::<prop::sample::Index>(), any::<prop::sample::Index>())),
        cut in prop::option::of(any::<prop::sample::Index>()),
        damage_stored in any::<bool>(),
    ) {
        let _serial = serial();
        let folder = Folder::new("damaged");
        let damage = |mut data: Vec<u8>| {
            for (at, value) in &flips {
                let at = at.index(data.len());
                data[at] = *value;
            }
            // A piece of it again at the end.
            if let Some((from, to)) = moved {
                let (from, to) = (from.index(data.len()), to.index(data.len()));
                data.extend_from_within(from.min(to)..from.max(to));
            }
            if let Some(cut) = cut {
                data.truncate(cut.index(data.len()));
            }
            data
        };
        let data = if damage_stored {
            damage(stored(kind, MESSAGE))
        } else {
            stored(kind, &damage(MESSAGE.to_vec()))
        };
        let path = folder.0.join("a.eml");
        std::fs::write(&path, data).unwrap();
        let _ = bounded(|| open(&path));
    }
}

/// Messages made to take long or to need much memory.
#[test]
#[allow(clippy::too_many_lines)] // One table of messages.
fn hostile_messages_take_little_time_and_memory() {
    let _serial = serial();
    let folder = Folder::new("hostile");
    let path = folder.0.join("a.eml");
    let multipart = |level: usize| {
        format!(
            "Content-Type: multipart/mixed; boundary={}{level}\n\n",
            "b".repeat(900)
        )
    };
    let mut deep = String::new();
    for level in 0..5000 {
        deep.push_str(&multipart(level));
        deep.push_str(&["--", &"b".repeat(900), &level.to_string(), "\n"].concat());
    }
    let almost: String = (0..30).map(multipart).collect::<String>()
        + &format!("--{}x\n", "b".repeat(900)).repeat(5000);
    let cases: Vec<(&str, String)> = vec![
        ("deep", deep),
        ("almost boundaries", almost),
        (
            "words without an end",
            format!("Subject: {}\n\nx", "=?a?q? ".repeat(40_000)),
        ),
        (
            "words that are none",
            format!("Subject: {}?=\n\nx", "=?a?x?".repeat(40_000)),
        ),
        (
            "question marks",
            format!("Subject: {}\n\nx", "=?".repeat(120_000)),
        ),
        (
            "words",
            format!("Subject: {}\n\nx", "=?utf-8?b?w6k=?= ".repeat(14_000)),
        ),
        (
            "parameters",
            format!(
                "Subject: x\nContent-Type: text/plain{}\n\nx",
                ";a*0*=x".repeat(30_000)
            ),
        ),
        (
            "folded",
            format!("Subject: x\n{}\nx", " \n".repeat(100_000)),
        ),
        (
            "fields",
            format!("Subject: x\n{}\nx", "a:\n".repeat(200_000)),
        ),
        (
            "no end of the header",
            format!("Subject: x\n{}", "a: b\n".repeat(2_000_000)),
        ),
        ("one line", format!("Subject: {}", "a".repeat(20_000_000))),
        (
            "spaces",
            format!(
                "Subject: x\nContent-Transfer-Encoding: quoted-printable\n\n{}",
                "= ".repeat(5_000_000)
            ),
        ),
        (
            "tags",
            format!(
                "Subject: x\nContent-Type: text/html\n\n{}",
                "<meta charset <!--".repeat(500_000)
            ),
        ),
        (
            "empty parts",
            format!(
                "Subject: x\nContent-Type: multipart/digest; boundary=b\n\n{}",
                "--b\n\n".repeat(2_000_000)
            ),
        ),
        (
            "same names",
            format!(
                "Subject: x\nContent-Type: multipart/mixed; boundary=b\n\n{}",
                "--b\nContent-Type: a/b; name=x\n\n1\n".repeat(200_000)
            ),
        ),
        (
            "long parts of headers",
            format!(
                "Subject: x\nContent-Type: multipart/mixed; boundary=b\n\n{}",
                format!(
                    "--b\nContent-Type: a/b; name=\"{}\"\n\n1\n",
                    "=?a?q? ".repeat(9000)
                )
                .repeat(300)
            ),
        ),
    ];
    for (name, message) in cases {
        std::fs::write(&path, &message).unwrap();
        drop(message);
        let started = Instant::now();
        let listed = bounded(|| open(&path)).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(listed.contains(&"headers.txt".to_owned()), "{name}");
        // Seconds in a build without optimisation; quadratic work would take minutes.
        assert!(started.elapsed() < Duration::from_secs(30), "{name}");
    }
    // Compressed to almost nothing.
    let mut bomb = b"Subject: x\n\n".to_vec();
    bomb.resize(400 << 20, b'a');
    std::fs::write(&path, stored(2, &bomb)).unwrap();
    drop(bomb);
    let error = bounded(|| open(&path)).unwrap_err();
    assert!(matches!(error, VfsError::InvalidArchive { .. }), "{error}");
}

#[test]
fn a_cancelled_listing_stops() {
    let _serial = serial();
    let folder = Folder::new("cancel");
    let path = folder.0.join("a.eml");
    std::fs::write(&path, MESSAGE).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let root = Location::Archive {
        container: Box::new(Location::local(&path)),
        inner: ArchivePath("".into()),
    };
    let error = ArchiveVfs::default().read_dir(&root, &cancel, &mut |_| {});
    assert!(matches!(error, Err(VfsError::Cancelled)));
    let mut byte = [0];
    assert!(std::fs::File::open(&path).unwrap().read(&mut byte).is_ok());
}

/// A message with everything the reader knows, in sectors of 512 or 4096 bytes.
fn outlook(kind: usize) -> Vec<u8> {
    let rtf = b"{\\rtf1\\ansi\\ansicpg1250\\fromhtml1 \\deff0{\\fonttbl{\\f0\\fcharset238 A;}}\
        {\\*\\htmltag64 <p>}\\htmlrtf \\par\\htmlrtf0 Za\\'bf\\u322 ?{\\*\\htmltag72 </p>}}";
    let message = match kind {
        0 | 1 => outlook_builder::message(),
        _ => Mapi::default()
            .text(
                0x7D,
                "Subject: x\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\n",
            )
            .binary(0x1009, &outlook_builder::compressed_rtf(rtf))
            .attachment(Mapi::default().text(0x3707, "a").object(vec![Node::Storage(
                "b".into(),
                vec![Node::Stream("c".into(), vec![1; 5000])],
            )])),
    };
    outlook_builder::compound(&message.outer(), if kind == 1 { 4096 } else { 512 })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), ..ProptestConfig::default() })]

    #[test]
    fn damaged_messages_of_outlook_fail_cleanly(
        kind in 0_usize..3,
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
        // Numbers in the header, the directory and the allocation tables.
        numbers in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<bool>(), prop_oneof![0..400_u32, any::<u32>(), 0xFFFF_FFF0..=u32::MAX]),
            0..6,
        ),
        moved in prop::option::of((any::<prop::sample::Index>(), any::<prop::sample::Index>(), 1_usize..40)),
        cut in prop::option::weighted(0.2, any::<prop::sample::Index>()),
    ) {
        let _serial = serial();
        let folder = Folder::new("outlook");
        let mut data = outlook(kind);
        let tables = data.len() - data.len() / 8;
        for (at, near_the_end, value) in &numbers {
            let at = if *near_the_end {
                tables + at.index(data.len() - tables)
            } else {
                at.index(512)
            };
            let at = (at / 4 * 4).min(data.len() - 4);
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (at, value) in &flips {
            let at = at.index(data.len());
            data[at] = *value;
        }
        if let Some((from, to, count)) = moved {
            // Entries of the directory over others.
            let len = count * 128;
            let from = from.index((data.len() - len) / 128) * 128;
            let to = to.index((data.len() - len) / 128) * 128;
            data.copy_within(from..from + len, to);
        }
        if let Some(cut) = cut {
            data.truncate(cut.index(data.len()));
        }
        let path = folder.0.join("a.msg");
        std::fs::write(&path, data).unwrap();
        let _ = bounded(|| open_outlook(&Location::local(&path), 2));
    }
}

/// The places of the streams in the directory of a file with sectors of 512 bytes.
fn streams_of(data: &[u8]) -> Vec<usize> {
    (512..data.len() - 127)
        .step_by(128)
        .filter(|&at| data[at..].starts_with(b"_\0_\0") && data[at + 66] == 2)
        .collect()
}

/// Compound files made to take long or to need much memory.
#[test]
#[allow(clippy::too_many_lines)] // One table of messages.
fn hostile_messages_of_outlook_take_little_time_and_memory() {
    let _serial = serial();
    let folder = Folder::new("hostile-outlook");
    let path = folder.0.join("a.msg");
    let empty = |count: usize| -> Vec<Node> {
        (0..count)
            .map(|number| Node::Stream(format!("__substg1.0_{number:08X}"), Vec::new()))
            .collect()
    };
    let with = |more: Vec<Node>| {
        let mut nodes = Mapi::default().text(0x37, "x").outer();
        nodes.extend(more);
        outlook_builder::compound(&nodes, 512)
    };
    let numbered = |prefix: &str, count: usize, nodes: &[Node]| -> Vec<Node> {
        (0..count)
            .map(|number| Node::Storage(format!("{prefix}{number:08X}"), nodes.to_vec()))
            .collect()
    };
    let mut deep = Vec::new();
    for _ in 0..1500 {
        deep = vec![Node::Storage("a".into(), deep)];
    }
    // All streams are the whole file, or say so.
    let mut shared = with(numbered(
        "__attach_version1.0_#",
        900,
        &Mapi::default().binary(0x3701, &[1; 9000]).inner(),
    ));
    for at in streams_of(&shared) {
        shared[at + 116..at + 120].fill(0);
        shared[at + 120..at + 124].copy_from_slice(&0x7FFF_FFFF_u32.to_le_bytes());
    }
    // Every sector is followed by the first.
    let mut looped = outlook_builder::message()
        .attachment(Mapi::default().binary(0x3701, &vec![1; 8 << 20]))
        .file();
    let tables = u32::from_le_bytes(*looped[44..].first_chunk().unwrap());
    for table in 0..tables as usize {
        let at = 76 + table * 4;
        let table = u32::from_le_bytes(*looped[at..].first_chunk().unwrap()) as usize;
        looped[(table + 1) * 512..(table + 2) * 512].fill(0);
    }
    let rtf = |rtf: Vec<u8>| {
        Mapi::default()
            .text(0x37, "x")
            .binary(0x1009, &outlook_builder::compressed_rtf(&rtf))
            .file()
    };
    // Each two bytes repeat seventeen of what came before.
    let mut repeats = Vec::new();
    for _ in 0..400_000 {
        repeats.push(0xFF);
        repeats.extend([0, 0x0F].repeat(8));
    }
    let mut bomb = (u32::try_from(repeats.len()).unwrap() + 12)
        .to_le_bytes()
        .to_vec();
    bomb.extend(u32::MAX.to_le_bytes());
    bomb.extend(b"LZFu\0\0\0\0");
    bomb.extend(repeats);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("entries", with(empty(99_000))),
        (
            "recipients",
            with(numbered(
                "__recip_version1.0_#",
                24_000,
                &Mapi::default()
                    .text(0x3001, &"n".repeat(100))
                    .text(0x39FE, "a@example.org")
                    .inner(),
            )),
        ),
        (
            "attachments",
            with(numbered(
                "__attach_version1.0_#",
                30_000,
                &Mapi::default().text(0x3707, "x").inner(),
            )),
        ),
        (
            "attached messages",
            with(numbered(
                "__attach_version1.0_#",
                8000,
                &Mapi::default()
                    .object(Mapi::default().text(0x37, "x").inner())
                    .inner(),
            )),
        ),
        (
            "deep",
            Mapi::default()
                .attachment(Mapi::default().object(deep))
                .file(),
        ),
        ("shared", shared),
        ("looped", looped),
        ("open groups", rtf(b"{\\rtf1".repeat(1_000_000))),
        (
            "groups with a page",
            rtf([
                b"{\\rtf1\\ansi\\fromhtml1 ".to_vec(),
                b"{\\*\\htmltag ".repeat(600_000),
            ]
            .concat()),
        ),
        (
            "fonts",
            rtf([
                b"{\\rtf1\\ansi{\\fonttbl".to_vec(),
                (0..400_000)
                    .flat_map(|font| format!("{{\\f{font}\\fcharset128 x;}}").into_bytes())
                    .collect(),
            ]
            .concat()),
        ),
        (
            "one word",
            rtf([b"{\\rtf1\\".to_vec(), vec![b'a'; 6_000_000]].concat()),
        ),
        (
            "repeats",
            Mapi::default().text(0x37, "x").binary(0x1009, &bomb).file(),
        ),
        (
            "long texts",
            Mapi::default()
                .text(0x37, &"x".repeat(4_000_000))
                .text(0x7D, &"a: b\r\n".repeat(1_000_000))
                .text(0x1000, &"\0".repeat(4_000_000))
                .file(),
        ),
    ];
    for (name, message) in cases {
        std::fs::write(&path, &message).unwrap();
        drop(message);
        let started = Instant::now();
        let listed = bounded(|| open_outlook(&Location::local(&path), 0));
        // Without a mark of its end, the directory of "looped" is not readable.
        match listed {
            Ok(listed) => assert!(listed.contains(&"headers.txt".to_owned()), "{name}"),
            Err(error) => assert!(name == "looped", "{name}: {error}"),
        }
        assert!(started.elapsed() < Duration::from_secs(30), "{name}");
    }
    // More than any message has.
    std::fs::write(&path, with(empty(101_000))).unwrap();
    let error = bounded(|| open_outlook(&Location::local(&path), 0)).unwrap_err();
    assert!(matches!(error, VfsError::InvalidArchive { .. }), "{error}");
}

#[test]
fn the_message_of_outlook_is_read_as_it_is_stored() {
    let _serial = serial();
    let folder = Folder::new("outlook-whole");
    let path = folder.0.join("a.msg");
    for (kind, expected) in [
        (0, &outlook_builder::NAMES[..]),
        (1, &outlook_builder::NAMES),
        (2, &["a", "headers.txt", "message.html"]),
    ] {
        std::fs::write(&path, outlook(kind)).unwrap();
        let mut names = open_outlook(&Location::local(&path), 2).unwrap();
        names.sort();
        assert_eq!(names, expected);
    }
}

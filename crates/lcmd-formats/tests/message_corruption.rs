//! Corruption tests of the reader for e-mail messages: messages with all it knows,
//! flipped, cut and repeated, stored plain and compressed, and hostile ones (deep
//! multiparts, many boundaries, endless encoded words), are listed and read whole with
//! a cap on the memory allocated at the same time and on the time taken. A case fails
//! on a panic, on an allocation beyond the cap (the test process aborts with "memory
//! allocation of N bytes failed"), on running too long, or when a member that was
//! listed does not read as many bytes.
//!
//! `LCMD_CORRUPTION_CASES=N` runs more cases than the default.

use std::alloc::System;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cap::Cap;
use lcmd_formats::archive::ArchiveVfs;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Location, Vfs, VfsError};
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

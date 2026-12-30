//! Corruption tests of the reader for mailboxes in one file: mailboxes of every kind,
//! flipped, cut and repeated, and hostile ones (many separators, lengths that are wrong,
//! lines and headers without an end), are listed and read whole with a cap on the memory
//! allocated at the same time and on the time taken. A case fails on a panic, on an
//! allocation beyond the cap (the test process aborts with "memory allocation of N bytes
//! failed"), on running too long, or when a message does not read as many bytes as were
//! listed.
//!
//! `LCMD_CORRUPTION_CASES=N` runs more cases than the default.

use std::alloc::System;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cap::Cap;
use lcmd_formats::archive::ArchiveVfs;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, Location, Vfs, VfsError};
use proptest::prelude::*;

/// Most bytes that may be allocated at the same time while a mailbox is listed that has
/// few messages.
const MAX_BYTES: usize = 32 << 20;
/// The longest a case may take.
const MAX_SECONDS: u64 = 60;
const LINE: &str = "From ann@example.org Tue Nov 14 22:13:20 2023\n";

#[global_allocator]
static ALLOCATOR: Cap<System> = Cap::new(System, usize::MAX);

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bounded<T>(bytes: usize, body: impl FnOnce() -> T) -> T {
    let base = ALLOCATOR.allocated();
    ALLOCATOR.set_limit(base + bytes).unwrap();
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
        let path = std::env::temp_dir().join(format!("lcmd-mailbox-{name}-{}", std::process::id()));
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

fn list(vfs: &ArchiveVfs, path: &Path) -> Result<Vec<Entry>, VfsError> {
    let root = Location::Archive {
        container: Box::new(Location::local(path)),
        inner: ArchivePath("".into()),
    };
    let mut entries = Vec::new();
    vfs.read_dir(&root, &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })?;
    Ok(entries)
}

/// Lists the mailbox `path`, reads every message and lists that; how many there are.
fn open(path: &Path) -> Result<usize, VfsError> {
    let vfs = ArchiveVfs::default();
    let entries = list(&vfs, path)?;
    for entry in &entries {
        let mut reader = vfs.open_read(&entry.location)?;
        let read = std::io::copy(&mut reader, &mut std::io::sink()).unwrap();
        assert_eq!(Some(read), entry.size, "{}", entry.location);
    }
    Ok(entries.len())
}

fn mailbox() -> Vec<u8> {
    let inner = format!("one\n\n{LINE}Subject: quoted\n\ntwo\n");
    [
        LINE,
        "Date: 14 Nov 2023 22:13:20 +0100\n\
         From: Mail System Internal Data <MAILER-DAEMON@host>\n\
         Subject: DON'T DELETE THIS MESSAGE -- FOLDER INTERNAL DATA\n\
         X-IMAP: 1700000000 0000000001\n\ntext\n\n",
        LINE,
        "From: =?utf-8?q?=C5=BC?= <z@example.org>\nSubject: =?iso-8859-2?b?v/PzdA==?=\n\
         Date: Tue, 14 Nov 2023 23:13:20 +0100\n\n>From here\n\n",
        LINE,
        &format!("Content-Length: {}\n\n{inner}\n", inner.len()),
        "From - Tue Nov 14 22:13:20 2023\r\n",
        "X-Mozilla-Status: 0009\r\nX-Mozilla-Status2: 00000000\r\nTo: x\r\n\r\ntext\r\n\r\n",
        "From \r\nX-Mozilla-Status: 0001\r\nTo: x\r\n\r\ntext\r\n\r\n",
    ]
    .concat()
    .into_bytes()
}

fn cases() -> u32 {
    std::env::var("LCMD_CORRUPTION_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(300)
}

#[test]
fn the_mailbox_is_read_as_it_is_stored() {
    let _serial = serial();
    let folder = Folder::new("whole");
    let path = folder.0.join("a.mbox");
    std::fs::write(&path, mailbox()).unwrap();
    assert_eq!(open(&path).unwrap(), 4);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), ..ProptestConfig::default() })]

    #[test]
    fn damaged_mailboxes_fail_cleanly(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
        moved in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>()), 0..4,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let _serial = serial();
        let folder = Folder::new("damaged");
        let mut data = mailbox();
        // Not in the first separator, or it is no mailbox.
        for (at, value) in flips {
            let at = LINE.len() + at.index(data.len() - LINE.len());
            data[at] = value;
        }
        for (from, to) in moved {
            let (from, to) = (from.index(data.len()), to.index(data.len()));
            data.extend_from_within(from.min(to)..from.max(to));
        }
        if let Some(cut) = cut {
            data.truncate(cut.index(data.len()));
        }
        let path = folder.0.join("a.mbox");
        std::fs::write(&path, data).unwrap();
        let _ = bounded(MAX_BYTES, || open(&path));
    }
}

/// Mailboxes made to take long or to need much memory.
#[test]
fn hostile_mailboxes_take_little_time_and_memory() {
    let _serial = serial();
    let folder = Folder::new("hostile");
    let path = folder.0.join("a.mbox");
    let start = format!("{LINE}Subject: x\n");
    let huge = format!("{LINE}Content-Length: 99999999\n\nx\n");
    // (what, the mailbox, how many messages it has)
    let cases: Vec<(&str, String, usize)> = vec![
        (
            "one line",
            format!("{start}\n{}", "a".repeat(50_000_000)),
            1,
        ),
        ("NUL", format!("{start}\n{}", "\0".repeat(50_000_000)), 1),
        (
            "no end of the header",
            format!("{start}{}", "a: b\n".repeat(10_000_000)),
            1,
        ),
        (
            "one field",
            format!("{start}a: {}", "b".repeat(50_000_000)),
            1,
        ),
        (
            "empty lines",
            format!("{start}{}", "\n".repeat(20_000_000)),
            1,
        ),
        (
            "almost separators",
            format!("{start}\n{}", "From \n".repeat(5_000_000)),
            1,
        ),
        (
            "separators without a header",
            format!("{start}\n{}", LINE.repeat(1_000_000)),
            1,
        ),
        (
            "days",
            format!(
                "{start}\n{}",
                format!("From {}\nA: b\n", "Tue ".repeat(240)).repeat(20_000)
            ),
            1,
        ),
        (
            "a length to the end over many separators",
            format!(
                "{LINE}Content-Length: {}\n\n{}",
                9000 * (LINE.len() + 5),
                format!("{LINE}A: b\n").repeat(9000)
            ),
            1,
        ),
        ("wrong lengths", huge.repeat(20_000), 20_000),
        (
            "long fields",
            format!("{LINE}Subject: {}\n\n", "=?utf-8?b?w6k=?= ".repeat(3000)).repeat(500),
            500,
        ),
    ];
    for (what, data, count) in cases {
        std::fs::write(&path, data).unwrap();
        let started = Instant::now();
        let bytes = MAX_BYTES + count * 2048;
        let listed = bounded(bytes, || list(&ArchiveVfs::default(), &path)).unwrap();
        assert_eq!(listed.len(), count, "{what}");
        println!("{what}: {:?}", started.elapsed());
        if count <= 500 {
            assert_eq!(bounded(bytes, || open(&path)).unwrap(), count, "{what}");
        }
    }
}

/// Ten million messages: as many as the limit are listed, and the note about the others.
/// What is kept of each message is less than 1 KiB.
#[test]
fn the_number_of_messages_is_limited() {
    const LISTED: usize = 450_000;
    let _serial = serial();
    let folder = Folder::new("many");
    let path = folder.0.join("a.mbox");
    std::fs::write(
        &path,
        "From a Tue Nov 14 22:13:20 2023\nA:\n".repeat(10_000_000),
    )
    .unwrap();
    let vfs = ArchiveVfs::default();
    let started = Instant::now();
    let count = bounded(LISTED * 1024 + MAX_BYTES, || {
        let root = Location::Archive {
            container: Box::new(Location::local(&path)),
            inner: ArchivePath("".into()),
        };
        let mut count = 0;
        vfs.read_dir(&root, &CancelToken::default(), &mut |chunk| {
            count += chunk.len();
        })
        .unwrap();
        count
    });
    println!("ten million messages: {:?}", started.elapsed());
    assert_eq!(count, LISTED + 1);
}

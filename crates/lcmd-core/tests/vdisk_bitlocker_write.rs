//! Writing into unlocked `BitLocker` volumes through `ArchiveVfs` and the
//! jobs: bare volumes and partitions of raw MBR and GPT disks and of a
//! dynamic VHD, made by `fixtures/vdisk/bitlocker_make.py` (password
//! `secret`): `bitlocker-xts128.img` (AES-XTS-128), `bitlocker-elephant256.img`
//! (AES-CBC-256 with the Elephant diffuser) and `bitlocker-cbc128-togo.img`
//! (AES-CBC-128, `BitLocker` To Go layout). Once unlocked their FAT volume
//! takes changes, which read back after the key is forgotten and the volume
//! is unlocked again; nothing new is stored in plain, and the volume header
//! and the FVE metadata blocks are never written. A copy job into a volume
//! whose key it does not have asks for the password once (again after a
//! wrong one); a wrong password or a cancelled question leaves the image as
//! it was, and so does a copy into a volume whose conversion is not complete.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images in `DIR`, to check
//! them with `dislocker-file` and, decrypted, `fsck.fat -n`.
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
#[allow(dead_code)]
mod builder;
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::{
    Answer, BasicPlatform, CancelToken, Copy, Delete, Entry, JobEvent, JobManager, JobQuestion,
    JobState, Location, Outcome, Password, Vfs, VfsRegistry, WriteOpts,
};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut entries: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })
    .unwrap_or_else(|error| panic!("{location}: {error}"));
    let mut names: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .unwrap_or_else(|error| panic!("{location}: {error}"))
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

fn store(vfs: &dyn Vfs, location: &Location, data: &[u8]) {
    let mut writer = vfs
        .open_write(location, WriteOpts)
        .unwrap_or_else(|error| panic!("{location}: {error}"));
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
}

/// Whether `haystack` holds 64 bytes of `needle` (from byte 1000 on).
fn holds_plain(haystack: &[u8], needle: &[u8]) -> bool {
    let piece = &needle[1000..1064];
    haystack.windows(piece.len()).any(|window| window == piece)
}

/// The sectors of `bytes` that start a `BitLocker` volume header or an FVE
/// metadata block (`-FVE-FS-`, or the `MSWIN4.1` boot sector of To Go),
/// with their first 4 KiB: the metadata that must never be written.
fn metadata(bytes: &[u8]) -> Vec<(usize, Vec<u8>)> {
    bytes
        .chunks(512)
        .enumerate()
        .filter(|(_, sector)| {
            sector.starts_with(b"-FVE-FS-")
                || matches!(sector.get(3..11), Some(b"-FVE-FS-" | b"MSWIN4.1"))
        })
        .map(|(index, _)| {
            let at = index * 512;
            (at, bytes[at..(at + 4096).min(bytes.len())].to_vec())
        })
        .collect()
}

/// An image holding a `BitLocker` volume, in a fresh folder.
struct Image {
    dir: tempfile::TempDir,
    path: PathBuf,
    /// The folder of the volume (empty: a bare volume at the root).
    folder: &'static str,
    /// The bytes of the image as made.
    original: Vec<u8>,
}

impl Image {
    fn new(name: &str, bytes: Vec<u8>, folder: &'static str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, &bytes).unwrap();
        // The volume header and three metadata blocks.
        assert_eq!(metadata(&bytes).len(), 4, "{name}");
        Self {
            dir,
            path,
            folder,
            original: bytes,
        }
    }

    /// The images written here (`all`) or a few of them.
    fn some(all: bool) -> Vec<Self> {
        let xts = fixtures::vdisk("bitlocker-xts128.img");
        let elephant = fixtures::vdisk("bitlocker-elephant256.img");
        let togo = fixtures::vdisk("bitlocker-cbc128-togo.img");
        let gpt = builder::GptDisk::new()
            .partition(builder::BASIC_DATA, "stick", &elephant)
            .build();
        let mut images = vec![
            Self::new("usb.img", xts.clone(), ""),
            Self::new("gpt.img", gpt.bytes.clone(), "stick – BitLocker – 240 KiB"),
        ];
        if all {
            let mbr = builder::MbrDisk::new().primary(0x0C, 2048, &togo).build();
            let vhd = builder::vhd_dynamic(&gpt.bytes, 64 << 10);
            images.push(Self::new(
                "togo.img",
                mbr.bytes,
                "Partition 1 – BitLocker – 240 KiB",
            ));
            images.push(Self::new(
                "gpt.vhd",
                vhd.bytes,
                "stick – BitLocker – 240 KiB",
            ));
        }
        images
    }

    fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    fn location(&self) -> Location {
        Location::local(&self.path)
    }

    /// Where the password is asked for: the image of a bare volume, the
    /// partition folder otherwise.
    fn locked(&self) -> Location {
        if self.folder.is_empty() {
            self.location()
        } else {
            at(&self.location(), self.folder)
        }
    }

    fn inside(&self, path: &str) -> Location {
        match (self.folder.is_empty(), path.is_empty()) {
            (true, _) => at(&self.location(), path),
            (false, true) => at(&self.location(), self.folder),
            (false, false) => at(&self.location(), &format!("{}/{path}", self.folder)),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(&self.path).unwrap()
    }

    /// A fresh `ArchiveVfs` with the volume unlocked.
    fn unlocked(&self) -> ArchiveVfs {
        let vfs = ArchiveVfs::default();
        self.unlock(&vfs);
        vfs
    }

    fn unlock(&self, vfs: &ArchiveVfs) {
        if !self.folder.is_empty() {
            // The partitions are listed first.
            list(vfs, &at(&self.location(), ""));
        }
        vfs.check_password(
            &self.locked(),
            &Password::new("secret"),
            &CancelToken::default(),
        )
        .unwrap();
    }

    /// The volume header and the metadata blocks are as they were.
    fn assert_metadata_kept(&self) {
        assert!(
            metadata(&self.bytes()) == metadata(&self.original),
            "{}: the BitLocker metadata changed",
            self.name()
        );
    }

    fn keep(&self, label: &str) {
        if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
            let to = Path::new(&keep).join(label);
            fs::create_dir_all(&to).unwrap();
            for entry in fs::read_dir(self.dir.path()).unwrap() {
                let entry = entry.unwrap();
                fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }
}

#[test]
fn unlocked_bitlocker_volumes_take_changes_that_read_back_after_unlocking_again() {
    for image in Image::some(true) {
        let name = image.name();
        let vfs = image.unlocked();
        assert_eq!(
            list(&vfs, &image.inside("")),
            ["BIG.TXT", "Docs", "README.TXT"]
        );
        // Writable once unlocked.
        let info = vfs.info(&image.inside(""));
        assert_eq!(info.read_only, None, "{name}");
        vfs.create_dir(&image.inside("New folder")).unwrap();
        let data = pattern(2_000, name.len());
        store(
            &vfs,
            &image.inside("New folder/data with a long name.bin"),
            &data,
        );
        store(&vfs, &image.inside("SMALL.TXT"), b"small");
        vfs.rename(&image.inside("README.TXT"), &image.inside("Read me.txt"))
            .unwrap();
        vfs.remove(&image.inside("Docs/notes.txt"), false).unwrap();
        vfs.remove(&image.inside("Docs"), false).unwrap();
        // Nothing of the new file is in the image in plain, and the
        // metadata was not touched.
        let bytes = image.bytes();
        assert!(!holds_plain(&bytes, &data), "{name}: written in plain");
        image.assert_metadata_kept();
        // The key forgotten, unlocked again.
        vfs.forget_passwords();
        for vfs in [vfs, ArchiveVfs::default()] {
            image.unlock(&vfs);
            assert_eq!(
                list(&vfs, &image.inside("")),
                ["BIG.TXT", "New folder", "Read me.txt", "SMALL.TXT"],
                "{name}"
            );
            assert_eq!(
                read(&vfs, &image.inside("Read me.txt")),
                b"hello from BitLocker\n",
                "{name}"
            );
            assert_eq!(
                read(&vfs, &image.inside("New folder/data with a long name.bin")),
                data,
                "{name}"
            );
            assert_eq!(read(&vfs, &image.inside("SMALL.TXT")), b"small");
        }
        image.keep(&name);
    }
}

/// Runs `operation` with a registry of its own (no key known) and answers
/// its questions from `answers` in order (`None`: cancel), returning the
/// questions asked and the outcome.
fn run<T: lcmd_core::Operation + 'static>(
    operation: T,
    answers: &[Option<&str>],
) -> (Vec<String>, Outcome) {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(120)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                let answer = match answers.get(questions.len()) {
                    Some(Some(password)) => Answer::Password(Password::new(password)),
                    _ => Answer::Abort,
                };
                questions.push(match question {
                    JobQuestion::Password { wrong, .. }
                    | JobQuestion::VolumePassword { wrong, .. } => {
                        format!("password wrong={wrong}")
                    }
                    other => format!("{other:?}"),
                });
                let _ = reply.send(answer);
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (questions, outcome),
            _ => {}
        }
    }
}

#[test]
fn copies_into_bitlocker_volumes_ask_for_the_password_once() {
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("copied.bin");
    let data = pattern(2_000, 3);
    fs::write(&source, &data).unwrap();
    for image in Image::some(false) {
        let name = image.name();
        // A wrong password, then the right one: asked again, copied.
        let (questions, outcome) = run(
            Copy::new(vec![Location::local(&source)], image.inside("")),
            &[Some("wrong"), Some("secret")],
        );
        assert_eq!(
            questions,
            ["password wrong=false", "password wrong=true"],
            "{name}"
        );
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        assert_eq!(
            read(&image.unlocked(), &image.inside("copied.bin")),
            data,
            "{name}"
        );
        assert!(!holds_plain(&image.bytes(), &data), "{name}: in plain");
        image.assert_metadata_kept();
    }
    // A wrong password and then cancelled, or cancelled at once: the image
    // is as it was.
    for answers in [&[Some("wrong"), None][..], &[None][..]] {
        for image in Image::some(false) {
            let name = image.name();
            let (questions, outcome) = run(
                Copy::new(vec![Location::local(&source)], image.inside("")),
                answers,
            );
            assert_eq!(questions.len(), answers.len(), "{name}: {questions:?}");
            assert!(outcome == Outcome::Cancelled, "{name}: {outcome:?}");
            assert!(image.bytes() == image.original, "{name}: changed");
        }
    }
}

#[test]
fn deleting_in_bitlocker_volumes_asks_for_the_password_and_deletes() {
    for image in Image::some(false) {
        let name = image.name();
        let (questions, outcome) = run(
            Delete::new(vec![image.inside("Docs"), image.inside("README.TXT")]),
            &[Some("secret")],
        );
        assert_eq!(questions, ["password wrong=false"], "{name}: {outcome:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        let vfs = image.unlocked();
        assert_eq!(list(&vfs, &image.inside("")), ["BIG.TXT"], "{name}");
        image.assert_metadata_kept();
    }
}

#[test]
fn copies_into_volumes_being_converted_change_nothing() {
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("copied.bin");
    fs::write(&source, b"not written").unwrap();
    let image = Image::new(
        "partial.img",
        fixtures::vdisk("bitlocker-xts256-partial.img"),
        "",
    );
    let (questions, outcome) = run(
        Copy::new(vec![Location::local(&source)], image.inside("")),
        &[Some("secret")],
    );
    assert_eq!(questions, ["password wrong=false"], "{outcome:?}");
    assert!(!outcome.is_success(), "{outcome:?}");
    assert!(image.bytes() == image.original, "changed");
}

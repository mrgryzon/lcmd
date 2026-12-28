//! Writing into unlocked LUKS volumes through `ArchiveVfs` and the jobs:
//! bare LUKS1 and LUKS2 images (`luks1.img`: AES-CBC-ESSIV, 512-byte
//! sectors; `luks2-argon2id.img`: AES-CBC-plain64, 4096-byte sectors) and
//! `luks2-reencrypted.img`: AES-CBC-ESSIV with a 256-bit key whose keyslot
//! area is AES-XTS with a 512-bit key, after `cryptsetup reencrypt`) and
//! LUKS partitions (`luks2-pbkdf2.img`: AES-XTS-plain64; `luks1.img`) of raw
//! GPT and MBR disks and of a dynamic VHD, all with the password `secret`. Once unlocked their FAT
//! volume takes changes, which read back after the key is forgotten and the
//! volume is unlocked again; nothing new is stored in plain and the LUKS
//! header is never written. A copy job into a volume whose key it does not
//! have asks for the password once (again after a wrong one); a wrong
//! password or a cancelled question leaves the image as it was.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images in `DIR`, to check
//! them with `cryptsetup --test-passphrase` and, decrypted, `fsck.fat -n`.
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

/// Whether `haystack` holds 64 bytes of `needle` (from byte 4096 on).
fn holds_plain(haystack: &[u8], needle: &[u8]) -> bool {
    let piece = &needle[4096..4096 + 64];
    haystack.windows(piece.len()).any(|window| window == piece)
}

/// An image holding a LUKS volume, in a fresh folder.
struct Image {
    dir: tempfile::TempDir,
    path: PathBuf,
    /// The folder of the volume (empty: a bare volume at the root).
    folder: &'static str,
    /// The bytes of the image as made.
    original: Vec<u8>,
    /// Where the LUKS volume starts in the image file, to check that its
    /// header is never written.
    volume_start: usize,
    /// How many bytes from `volume_start` on are never written: up to the
    /// encrypted data (the headers and keyslot areas) in raw images, where
    /// the volume is stored in one piece; the first 4 KiB in VHDs, whose
    /// blocks are stored in the order they were written.
    kept: usize,
}

/// Where the encrypted data of the LUKS volume `volume` starts: the LUKS1
/// payload offset, or the offset of the LUKS2 segment.
fn payload_start(volume: &[u8]) -> usize {
    if volume[6..8] == [0, 1] {
        return u32::from_be_bytes(volume[104..108].try_into().unwrap()) as usize * 512;
    }
    let json = &volume[4096..16_384];
    let json =
        std::str::from_utf8(&json[..json.iter().position(|byte| *byte == 0).unwrap()]).unwrap();
    let segments = &json[json.find("\"segments\"").unwrap()..];
    let offset = &segments[segments.find("\"offset\":\"").unwrap() + 10..];
    offset[..offset.find('"').unwrap()].parse().unwrap()
}

impl Image {
    fn new(name: &str, bytes: Vec<u8>, folder: &'static str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, &bytes).unwrap();
        let volume_start = bytes
            .windows(6)
            .position(|window| window == b"LUKS\xba\xbe")
            .expect("a LUKS header");
        let kept = if Path::new(name).extension() == Some("vhd".as_ref()) {
            4096
        } else {
            payload_start(&bytes[volume_start..])
        };
        Self {
            dir,
            path,
            folder,
            original: bytes,
            volume_start,
            kept,
        }
    }

    /// The fixtures written here.
    fn all() -> Vec<Self> {
        let luks1 = fixtures::vdisk("luks1.img");
        let argon2 = fixtures::vdisk("luks2-argon2id.img");
        let pbkdf2 = fixtures::vdisk("luks2-pbkdf2.img");
        let reencrypted = fixtures::vdisk("luks2-reencrypted.img");
        let mbr = builder::MbrDisk::new().primary(0x83, 2048, &luks1).build();
        let gpt = builder::GptDisk::new()
            .partition("CA7D7CCB-63ED-4C53-861C-1742536059CC", "vault", &pbkdf2)
            .build();
        let vhd = builder::vhd_dynamic(&gpt.bytes, 64 << 10);
        vec![
            Self::new("luks1.img", luks1, ""),
            Self::new("argon2.luks", argon2, ""),
            Self::new("reencrypted.img", reencrypted, ""),
            Self::new("mbr.img", mbr.bytes, "Partition 1 – LUKS1 – 1.06 MiB"),
            Self::new("gpt.img", gpt.bytes, "vault – LUKS2 – 576 KiB"),
            Self::new("gpt.vhd", vhd.bytes, "vault – LUKS2 – 576 KiB"),
        ]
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

    /// The LUKS header (LUKS1: the header and the key material; LUKS2:
    /// both header copies and the keyslot areas; in VHDs its first 4 KiB) is
    /// as it was.
    fn assert_header_kept(&self) {
        let start = self.volume_start;
        let end = start + self.kept;
        let after = self.bytes();
        let changed = (start..end).find(|&at| after[at] != self.original[at]);
        assert!(
            changed.is_none(),
            "{}: the LUKS header changed at {changed:?} (volume at {start}, data at {end})",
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
fn unlocked_luks_volumes_take_changes_that_read_back_after_unlocking_again() {
    for image in Image::all() {
        let name = image.name();
        let vfs = image.unlocked();
        assert_eq!(list(&vfs, &image.inside("")), ["Docs", "README.TXT"]);
        // Writable once unlocked.
        let info = vfs.info(&image.inside(""));
        assert_eq!(info.read_only, None, "{name}");
        vfs.create_dir(&image.inside("New folder")).unwrap();
        let big = pattern(12_000, name.len());
        store(
            &vfs,
            &image.inside("New folder/data with a long name.bin"),
            &big,
        );
        store(&vfs, &image.inside("SMALL.TXT"), b"small");
        vfs.rename(&image.inside("README.TXT"), &image.inside("Read me.txt"))
            .unwrap();
        vfs.remove(&image.inside("Docs/notes.txt"), false).unwrap();
        vfs.remove(&image.inside("Docs"), false).unwrap();
        // Nothing of the new file is in the image in plain, and the header
        // was not touched.
        let bytes = image.bytes();
        assert!(!holds_plain(&bytes, &big), "{name}: written in plain");
        image.assert_header_kept();
        // The key forgotten, unlocked again.
        vfs.forget_passwords();
        for vfs in [vfs, ArchiveVfs::default()] {
            image.unlock(&vfs);
            assert_eq!(
                list(&vfs, &image.inside("")),
                ["New folder", "Read me.txt", "SMALL.TXT"],
                "{name}"
            );
            assert_eq!(
                read(&vfs, &image.inside("Read me.txt")),
                b"hello from LUKS\n",
                "{name}"
            );
            assert_eq!(
                read(&vfs, &image.inside("New folder/data with a long name.bin")),
                big,
                "{name}"
            );
            assert_eq!(read(&vfs, &image.inside("SMALL.TXT")), b"small");
        }
        image.keep(&name);
    }
}

/// After the passwords are forgotten, a change needs the password again: the
/// writer kept from the last change does not keep the key.
#[test]
fn forgotten_passwords_lock_the_volume_for_changes_too() {
    for image in Image::all() {
        let name = image.name();
        let vfs = image.unlocked();
        store(&vfs, &image.inside("ONE.TXT"), b"one");
        vfs.forget_passwords();
        let error = vfs.create_dir(&image.inside("Two")).unwrap_err();
        assert!(error.password().is_some(), "{name}: {error}");
        image.unlock(&vfs);
        vfs.create_dir(&image.inside("Two")).unwrap();
        assert_eq!(
            list(&vfs, &image.inside("")),
            ["Docs", "ONE.TXT", "README.TXT", "Two"],
            "{name}"
        );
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
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                let answer = match answers.get(questions.len()) {
                    Some(Some(password)) => Answer::Password(Password::new(password)),
                    _ => Answer::Abort,
                };
                questions.push(match question {
                    JobQuestion::Password { wrong, .. } => format!("password wrong={wrong}"),
                    JobQuestion::VolumePassword { wrong, .. } => {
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
fn copies_into_luks_volumes_ask_for_the_password_once() {
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("copied.bin");
    let data = pattern(12_000, 3);
    fs::write(&source, &data).unwrap();
    for image in Image::all() {
        let name = image.name();
        // The right password: asked once, copied.
        let (questions, outcome) = run(
            Copy::new(vec![Location::local(&source)], image.inside("")),
            &[Some("secret")],
        );
        assert_eq!(questions, ["password wrong=false"], "{name}: {outcome:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        let vfs = image.unlocked();
        assert_eq!(read(&vfs, &image.inside("copied.bin")), data, "{name}");
        assert!(!holds_plain(&image.bytes(), &data), "{name}: in plain");
        image.assert_header_kept();
    }
    for image in Image::all() {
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
    }
    // A wrong password and then cancelled, or cancelled at once: the image
    // is as it was.
    for answers in [&[Some("wrong"), None][..], &[None][..]] {
        for image in Image::all() {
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
fn deleting_in_luks_volumes_asks_for_the_password_and_deletes() {
    for image in Image::all() {
        let name = image.name();
        let (questions, outcome) = run(
            Delete::new(vec![image.inside("Docs"), image.inside("README.TXT")]),
            &[Some("secret")],
        );
        assert_eq!(questions, ["password wrong=false"], "{name}: {outcome:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        let vfs = image.unlocked();
        assert!(list(&vfs, &image.inside("")).is_empty(), "{name}");
        image.assert_header_kept();
    }
}

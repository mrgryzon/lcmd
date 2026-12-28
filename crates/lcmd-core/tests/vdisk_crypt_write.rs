//! Writing into encrypted disk images through `ArchiveVfs` and the jobs:
//! LUKS-encrypted QCOW2 images (`qcow2-luks-gpt.qcow2`, made by qemu-img)
//! and VDI images encrypted as `VirtualBox` encrypts them (`vdi-xts*.vdi`
//! with their machine file `vdi-crypt.vbox`, made by `vdi_crypt.py`), all
//! with the password `secret`. Once unlocked their FAT partition takes
//! changes, which read back after the key is forgotten and the image is
//! unlocked again, and nothing new is stored in plain. A copy job into an
//! image whose key it does not have asks for the password once (again after
//! a wrong one); a wrong password or a cancelled question leaves the image as
//! it was. An encrypted image that is the parent of another image stays
//! read-only like any parent. An encrypted VDI copied without its machine
//! file is read-only (it may be encrypted), and a copy into it changes
//! nothing.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images (and the machine
//! file) in `DIR`, to check them with `qemu-img compare --object secret`
//! and `vdi_crypt.py --decrypt`.
#![allow(clippy::cast_possible_truncation)]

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
    Answer, BasicPlatform, CancelToken, Copy, Entry, JobEvent, JobManager, JobQuestion, JobState,
    Location, Outcome, Password, Vfs, VfsRegistry, WriteOpts,
};

/// The partition folder of every fixture.
const FOLDER: &str = "secret – FAT12 – 1008 KiB";
const VBOX: &str = "vdi-crypt.vbox";
/// The encrypted fixtures written here.
const IMAGES: [&str; 3] = ["qcow2-luks-gpt.qcow2", "vdi-xts256.vdi", "vdi-xts128.vdi"];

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

/// The fixture `name` in a fresh folder (a VDI with its machine file).
struct Image {
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Image {
    fn fixture(name: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, fixtures::vdisk(name)).unwrap();
        if name.to_ascii_lowercase().ends_with(".vdi") {
            fs::write(dir.path().join(VBOX), fixtures::vdisk(VBOX)).unwrap();
        }
        Self { dir, path }
    }

    fn location(&self) -> Location {
        Location::local(&self.path)
    }

    fn inside(&self, path: &str) -> Location {
        if path.is_empty() {
            at(&self.location(), FOLDER)
        } else {
            at(&self.location(), &format!("{FOLDER}/{path}"))
        }
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(&self.path).unwrap()
    }

    /// A fresh `ArchiveVfs` with the image unlocked.
    fn unlocked(&self) -> ArchiveVfs {
        let vfs = ArchiveVfs::default();
        vfs.check_password(
            &self.location(),
            &Password::new("secret"),
            &CancelToken::default(),
        )
        .unwrap();
        vfs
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
fn unlocked_images_take_changes_that_read_back_after_unlocking_again() {
    for name in IMAGES {
        let image = Image::fixture(name);
        let vfs = image.unlocked();
        vfs.create_dir(&image.inside("New folder")).unwrap();
        let big = pattern(150_000, name.len());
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
        // Nothing of the new file is in the image in plain.
        let bytes = image.bytes();
        assert!(!holds_plain(&bytes, &big), "{name}: written in plain");
        // The key forgotten, unlocked again.
        vfs.forget_passwords();
        for vfs in [vfs, ArchiveVfs::default()] {
            vfs.check_password(
                &image.location(),
                &Password::new("secret"),
                &CancelToken::default(),
            )
            .unwrap();
            assert_eq!(
                list(&vfs, &image.inside("")),
                ["New folder", "Read me.txt", "SMALL.TXT"],
                "{name}"
            );
            let greeting: &[u8] = if name.to_ascii_lowercase().ends_with(".vdi") {
                b"hello from an encrypted VDI\n"
            } else {
                b"hello from an encrypted QCOW2\n"
            };
            assert_eq!(read(&vfs, &image.inside("Read me.txt")), greeting, "{name}");
            assert_eq!(
                read(&vfs, &image.inside("New folder/data with a long name.bin")),
                big,
                "{name}"
            );
            assert_eq!(read(&vfs, &image.inside("SMALL.TXT")), b"small");
        }
        image.keep(name);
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
                        format!("volume password wrong={wrong}")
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
fn copies_into_encrypted_images_ask_for_the_password_once() {
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("copied.bin");
    let data = pattern(60_000, 3);
    fs::write(&source, &data).unwrap();
    for name in IMAGES {
        // The right password: asked once, copied.
        let image = Image::fixture(name);
        let (questions, outcome) = run(
            Copy::new(vec![Location::local(&source)], image.inside("")),
            &[Some("secret")],
        );
        assert_eq!(questions, ["password wrong=false"], "{name}: {outcome:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        let vfs = image.unlocked();
        assert_eq!(read(&vfs, &image.inside("copied.bin")), data, "{name}");
        assert!(!holds_plain(&image.bytes(), &data), "{name}: in plain");

        // A wrong password, then the right one: asked again, copied.
        let image = Image::fixture(name);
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

        // A wrong password and then cancelled, or cancelled at once: the
        // image is as it was.
        for answers in [&[Some("wrong"), None][..], &[None][..]] {
            let image = Image::fixture(name);
            let (questions, outcome) = run(
                Copy::new(vec![Location::local(&source)], image.inside("")),
                answers,
            );
            assert_eq!(questions.len(), answers.len(), "{name}: {questions:?}");
            assert!(outcome == Outcome::Cancelled, "{name}: {outcome:?}");
            assert!(image.bytes() == fixtures::vdisk(name), "{name}: changed");
        }
    }
}

/// Why the disk of the local VDI image at `path` cannot be changed (opened
/// with the files next to it), or `None`.
fn write_refusal(path: &Path) -> Option<&'static str> {
    use lcmd_core::vfs::archive::vdisk::{ContainerKind, Siblings, WriteSupport, open_disk_with};
    let bytes = fs::read(path).unwrap();
    let siblings = Siblings::of(path).unwrap();
    let disk = open_disk_with(
        &mut std::io::Cursor::new(&bytes),
        bytes.len() as u64,
        ContainerKind::VDI,
        Some(&siblings),
    )
    .unwrap();
    match disk.write_support() {
        WriteSupport::ReadOnly(reason) => Some(reason),
        WriteSupport::Writable(_) => None,
    }
}

/// An encrypted VDI copied without its machine file reads as noise and does
/// not say it is encrypted: its disk is read-only with the reason (and shows
/// no partition table), a copy job into it fails without asking for a
/// password and leaves it byte for byte as it was. Next to its machine file
/// it is locked, and writable once unlocked.
#[test]
fn encrypted_vdis_without_their_machine_file_are_read_only() {
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("copied.bin");
    let data = pattern(60_000, 5);
    fs::write(&source, &data).unwrap();
    for name in ["vdi-xts256.vdi", "vdi-xts128.vdi"] {
        let image = Image::fixture(name);
        fs::remove_file(image.dir.path().join(VBOX)).unwrap();
        let root = at(&image.location(), "");
        assert_eq!(
            write_refusal(&image.path),
            Some(
                "This VDI image may be encrypted by VirtualBox; to change it, open it in the folder of its virtual machine's .vbox file"
            ),
            "{name}"
        );
        let (questions, outcome) = run(Copy::new(vec![Location::local(&source)], root), &[]);
        assert!(questions.is_empty(), "{name}: {questions:?}");
        assert!(matches!(outcome, Outcome::Failed(_)), "{name}: {outcome:?}");
        assert!(image.bytes() == fixtures::vdisk(name), "{name}: changed");

        // With its machine file again: writable once unlocked.
        fs::write(image.dir.path().join(VBOX), fixtures::vdisk(VBOX)).unwrap();
        assert_eq!(
            write_refusal(&image.path),
            Some("Encrypted disk images cannot be changed yet"),
            "{name}: locked"
        );
        let (questions, outcome) = run(
            Copy::new(vec![Location::local(&source)], image.inside("")),
            &[Some("secret")],
        );
        assert_eq!(questions, ["password wrong=false"], "{name}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        assert_eq!(read(&image.unlocked(), &image.inside("copied.bin")), data);
    }
}

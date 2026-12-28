//! Unpack and Test of encrypted images and volumes: the job asks for the
//! password through its question channel (`JobQuestion::VolumePassword`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::jobs::{Operation, Outcome};
use crate::vfs::archive::fat::test_builder::FatBuilder;
use crate::vfs::archive::vdisk::test_builder::MbrDisk;
use crate::vfs::archive::vdisk::test_fixtures as fixtures;
use crate::{
    Answer, BasicPlatform, JobEvent, JobManager, JobQuestion, JobState, Location, Locked, Password,
    TestArchive, Unpack, VfsRegistry,
};

/// What the test answers to the next question.
#[derive(Clone, Copy)]
enum Reply {
    Password(&'static str),
    Skip,
    Abort,
}

/// A question the job asked: where, whether the last password was refused.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    location: Location,
    wrong: bool,
    kind: Locked,
}

fn manager() -> JobManager {
    JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform))
}

/// Runs `operation` on `manager`, answering its password questions with
/// `replies` in turn (`Abort` once they run out).
fn run(
    manager: &JobManager,
    operation: impl Operation + 'static,
    replies: &[Reply],
) -> (Outcome, Vec<Asked>) {
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    let mut replies = replies.iter();
    let mut asked = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(left) {
            Ok(JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            }) if event == id => return (outcome, asked),
            Ok(JobEvent::Question {
                id: event,
                question:
                    JobQuestion::VolumePassword {
                        archive,
                        wrong,
                        kind,
                    },
                reply,
            }) if event == id => {
                asked.push(Asked {
                    location: archive,
                    wrong,
                    kind,
                });
                let answer = match replies.next() {
                    Some(Reply::Password(text)) => Answer::Password(Password::new(text)),
                    Some(Reply::Skip) => Answer::Skip,
                    Some(Reply::Abort) | None => Answer::Abort,
                };
                reply.send(answer).unwrap();
            }
            Ok(JobEvent::Question { question, .. }) => panic!("unexpected question {question:?}"),
            Ok(_) => {}
            Err(_) => {
                manager.cancel(id);
                panic!("the job did not finish");
            }
        }
    }
}

/// An MBR disk: a small plain FAT12 partition and `volume` (a LUKS or
/// `BitLocker` volume) as partition 2.
fn disk_with(volume: &[u8]) -> Vec<u8> {
    let fat = FatBuilder::floppy()
        .label("PLAIN")
        .file("README.TXT", b"plain")
        .build()
        .bytes;
    MbrDisk::new()
        .primary(0x01, 2048, &fat)
        .primary(0x83, 8192, volume)
        .build()
        .bytes
}

/// The folders of `target` that start with `prefix`.
fn folder(target: &Path, prefix: &str) -> PathBuf {
    let mut found: Vec<PathBuf> = fs::read_dir(target)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(prefix))
        })
        .collect();
    assert_eq!(found.len(), 1, "{prefix}: {found:?}");
    found.remove(0)
}

fn skipped_of(outcome: &Outcome) -> Vec<Location> {
    match outcome {
        Outcome::Partial {
            skipped, errors, ..
        } => {
            assert!(errors.is_empty(), "{errors:?}");
            skipped.clone()
        }
        other => panic!("expected skipped entries, got {other:?}"),
    }
}

fn skipped_folder(image: &Path, folder: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(image)),
        inner: crate::location::ArchivePath(folder.into()),
    }
}

const LUKS_FOLDER: &str = "Partition 2 – LUKS2 – 576 KiB";

#[test]
fn luks_partitions_ask_for_the_password_and_ask_again_when_it_is_wrong() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("disk.img");
    fs::write(&image, disk_with(&fixtures::vdisk("luks2-pbkdf2.img"))).unwrap();
    let target = root.path().join("out");
    let (outcome, asked) = run(
        &manager(),
        Unpack::new(&image, &target),
        &[Reply::Password("wrong"), Reply::Password("secret")],
    );
    assert_eq!(outcome, Outcome::Ok);
    let location = skipped_folder(&image, LUKS_FOLDER);
    assert_eq!(
        asked,
        [
            Asked {
                location: location.clone(),
                wrong: false,
                kind: Locked::Volume,
            },
            Asked {
                location,
                wrong: true,
                kind: Locked::Volume,
            },
        ]
    );
    assert_eq!(
        fs::read(folder(&target, "Partition 1").join("README.TXT")).unwrap(),
        b"plain"
    );
    let unlocked = folder(&target, "Partition 2");
    assert!(unlocked.join("README.TXT").metadata().unwrap().len() > 0);
    assert!(unlocked.join("Docs").join("notes.txt").is_file());
}

#[test]
fn skipping_a_locked_volume_reports_it_and_unpacks_the_rest() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("disk.img");
    fs::write(&image, disk_with(&fixtures::vdisk("luks2-pbkdf2.img"))).unwrap();
    let target = root.path().join("out");
    let (outcome, asked) = run(&manager(), Unpack::new(&image, &target), &[Reply::Skip]);
    assert_eq!(skipped_of(&outcome), [skipped_folder(&image, LUKS_FOLDER)]);
    assert_eq!(asked.len(), 1);
    assert!(folder(&target, "Partition 1").join("README.TXT").is_file());
    assert!(!target.join(LUKS_FOLDER).exists());
    // Test reports the same volume as skipped.
    let (outcome, _) = run(&manager(), TestArchive::new(&image), &[Reply::Skip]);
    assert_eq!(skipped_of(&outcome), [skipped_folder(&image, LUKS_FOLDER)]);
}

#[test]
fn cancelling_the_password_question_cancels_the_job() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("disk.img");
    fs::write(&image, disk_with(&fixtures::vdisk("luks2-pbkdf2.img"))).unwrap();
    let target = root.path().join("out");
    let (outcome, asked) = run(&manager(), Unpack::new(&image, &target), &[Reply::Abort]);
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(asked.len(), 1);
    assert!(!target.join(LUKS_FOLDER).exists());
    let (outcome, _) = run(
        &manager(),
        TestArchive::new(&image),
        &[Reply::Password("wrong"), Reply::Abort],
    );
    assert_eq!(outcome, Outcome::Cancelled);
}

#[test]
fn test_reads_every_file_of_an_unlocked_volume_and_the_session_remembers_the_password() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("disk.img");
    fs::write(&image, disk_with(&fixtures::vdisk("luks2-pbkdf2.img"))).unwrap();
    let shared = manager();
    let (outcome, asked) = run(
        &shared,
        TestArchive::new(&image),
        &[Reply::Password("secret")],
    );
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 1));
    // The job asked once although it opens the image twice (plan and run), and
    // a later job of the session does not ask at all.
    let target = root.path().join("out");
    let (outcome, asked) = run(&shared, Unpack::new(&image, &target), &[]);
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 0));
    assert!(folder(&target, "Partition 2").join("README.TXT").is_file());
}

#[test]
fn only_the_selected_partitions_ask_for_their_passwords() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("disk.img");
    fs::write(&image, disk_with(&fixtures::vdisk("luks2-pbkdf2.img"))).unwrap();
    let plain = fs::read_dir({
        let probe = root.path().join("probe");
        let (_, _) = run(&manager(), Unpack::new(&image, &probe), &[Reply::Skip]);
        probe
    })
    .unwrap()
    .flatten()
    .next()
    .unwrap()
    .file_name();
    let target = root.path().join("out");
    let (outcome, asked) = run(
        &manager(),
        Unpack::new(&image, &target).selected(vec![PathBuf::from(plain)]),
        &[],
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 0);
    assert!(folder(&target, "Partition 1").join("README.TXT").is_file());
}

#[test]
fn bare_luks_and_bitlocker_images_ask_for_the_password() {
    let root = tempfile::tempdir().unwrap();
    for (name, bytes, password) in [
        ("vault.luks", fixtures::vdisk("luks2-pbkdf2.img"), "secret"),
        ("vault.img", fixtures::vdisk("luks2-argon2id.img"), "secret"),
        (
            "bitlocker.img",
            fixtures::vdisk("bitlocker-xts128.img"),
            "secret",
        ),
    ] {
        let image = root.path().join(name);
        fs::write(&image, bytes).unwrap();
        let target = root.path().join(format!("out-{name}"));
        let (outcome, asked) = run(
            &manager(),
            Unpack::new(&image, &target),
            &[Reply::Password("nope"), Reply::Password(password)],
        );
        assert_eq!(outcome, Outcome::Ok, "{name}");
        assert_eq!(asked.len(), 2, "{name}");
        assert_eq!(asked[0].location, Location::local(&image));
        assert!(asked[1].wrong);
        assert!(target.join("README.TXT").is_file(), "{name}");
        let (outcome, _) = run(
            &manager(),
            TestArchive::new(&image),
            &[Reply::Password(password)],
        );
        assert_eq!(outcome, Outcome::Ok, "{name}");
        // Skipping leaves nothing and says so.
        let skipped = root.path().join(format!("skipped-{name}"));
        let (outcome, _) = run(&manager(), Unpack::new(&image, &skipped), &[Reply::Skip]);
        assert_eq!(skipped_of(&outcome), [Location::local(&image)], "{name}");
        assert!(!skipped.join("README.TXT").exists());
    }
}

#[test]
fn encrypted_qcow2_images_ask_for_the_password() {
    let root = tempfile::tempdir().unwrap();
    for name in ["qcow2-luks-gpt.qcow2", "qcow2-aes-gpt.qcow2"] {
        let image = root.path().join(name);
        fs::write(&image, fixtures::vdisk(name)).unwrap();
        let target = root.path().join(format!("out-{name}"));
        let (outcome, asked) = run(
            &manager(),
            Unpack::new(&image, &target),
            &[Reply::Password("wrong"), Reply::Password("secret")],
        );
        assert_eq!(outcome, Outcome::Ok, "{name}");
        assert_eq!(asked.len(), 2, "{name}");
        assert_eq!(asked[0].location, Location::local(&image));
        assert!(!asked[0].wrong && asked[1].wrong);
        let volume = fs::read_dir(&target)
            .unwrap()
            .flatten()
            .next()
            .unwrap()
            .path();
        assert!(volume.join("README.TXT").is_file(), "{name}");
        assert!(volume.join("Docs").join("notes.txt").is_file(), "{name}");
        let (outcome, _) = run(
            &manager(),
            TestArchive::new(&image),
            &[Reply::Password("secret")],
        );
        assert_eq!(outcome, Outcome::Ok, "{name}");
        // Skip: the image is reported, nothing is written.
        let skipped = root.path().join(format!("skipped-{name}"));
        let (outcome, _) = run(&manager(), Unpack::new(&image, &skipped), &[Reply::Skip]);
        assert_eq!(skipped_of(&outcome), [Location::local(&image)], "{name}");
        assert!(!skipped.join("README.TXT").exists());
        // Cancel.
        let (outcome, _) = run(&manager(), TestArchive::new(&image), &[Reply::Abort]);
        assert_eq!(outcome, Outcome::Cancelled, "{name}");
    }
}

#[test]
fn encrypted_vdi_images_ask_for_the_password() {
    let root = tempfile::tempdir().unwrap();
    // The key store is in the machine file next to the image.
    fs::write(
        root.path().join("vdi-crypt.vbox"),
        fixtures::vdisk("vdi-crypt.vbox"),
    )
    .unwrap();
    let image = root.path().join("vdi-xts256.vdi");
    fs::write(&image, fixtures::vdisk("vdi-xts256.vdi")).unwrap();
    let target = root.path().join("out");
    let (outcome, asked) = run(
        &manager(),
        Unpack::new(&image, &target),
        &[Reply::Password("wrong"), Reply::Password("secret")],
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 2);
    let volume = fs::read_dir(&target)
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    assert!(volume.join("README.TXT").is_file());
    let (outcome, _) = run(
        &manager(),
        TestArchive::new(&image),
        &[Reply::Password("secret")],
    );
    assert_eq!(outcome, Outcome::Ok);
}

#[test]
fn a_snapshot_of_an_encrypted_vdi_asks_for_the_password_once() {
    use crate::vfs::archive::vdisk::test_builder::{
        VDI_DIFFERENCING, VDI_UUID_CREATE, uuid_text, vbox_add_child, vdi_child, vdi_uuid,
    };
    let root = tempfile::tempdir().unwrap();
    // The encrypted base and, one folder down, a snapshot of it that uses
    // its key store (registered in the machine file as its child).
    let base = fixtures::vdisk("vdi-xts256.vdi");
    fs::write(root.path().join("vdi-xts256.vdi"), &base).unwrap();
    let uuid = [0x61; 16];
    let name = format!("{{{}}}.vdi", uuid_text(&uuid));
    let vbox = String::from_utf8(fixtures::vdisk("vdi-crypt.vbox")).unwrap();
    let vbox = vbox_add_child(
        &vbox,
        &vdi_uuid(&base, VDI_UUID_CREATE),
        &uuid,
        &format!("Snapshots/{name}"),
    );
    fs::write(root.path().join("vdi-crypt.vbox"), vbox).unwrap();
    fs::create_dir(root.path().join("Snapshots")).unwrap();
    let image = root.path().join("Snapshots").join(&name);
    let child = vdi_child(
        &vec![0; 2 << 20],
        1 << 20,
        VDI_DIFFERENCING,
        &base,
        uuid,
        &[],
        &[],
    );
    fs::write(&image, child.bytes).unwrap();
    let target = root.path().join("out");
    let (outcome, asked) = run(
        &manager(),
        Unpack::new(&image, &target),
        &[Reply::Password("secret")],
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        asked,
        [Asked {
            location: Location::local(&image),
            wrong: false,
            kind: Locked::Volume,
        }]
    );
    let volume = fs::read_dir(&target)
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    assert_eq!(
        fs::read(volume.join("README.TXT")).unwrap(),
        b"hello from an encrypted VDI\n"
    );
}

#[test]
fn logical_volumes_unpack_into_folders_of_their_physical_volume() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("lvm.img");
    fs::write(&image, fixtures::vdisk("lvm-gpt.img")).unwrap();
    let target = root.path().join("out");
    let (outcome, asked) = run(&manager(), Unpack::new(&image, &target), &[]);
    assert_eq!(asked, []);
    let group = folder(&target, "Partition 2 – LVM2 (vg0)");
    assert_eq!(
        fs::read(folder(&group, "root – ext4").join("README.TXT")).unwrap(),
        b"hello from LVM\n"
    );
    assert_eq!(
        fs::read(folder(&group, "data – FAT").join("DATA.TXT")).unwrap(),
        b"data on a logical volume in two segments\n"
    );
    // Like other unreadable partitions, the thin pool is skipped; hidden
    // logical volumes are not unpacked at all.
    assert_eq!(outcome, Outcome::Ok);
    let names: Vec<String> = fs::read_dir(&group)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    // Selecting the pool says why it cannot be unpacked: it holds no files.
    let pool = PathBuf::from("Partition 2 – LVM2 (vg0)").join("pool – thin-pool – 64 KiB");
    let (outcome, _) = run(
        &manager(),
        Unpack::new(&image, root.path().join("pool")).selected(vec![pool]),
        &[],
    );
    assert!(
        matches!(&outcome, Outcome::Failed(error) if error.contains("thin pool")),
        "{outcome:?}"
    );
}

#[test]
fn encrypted_lvm_unpacks_after_one_password() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("lvm-luks.img");
    fs::write(&image, fixtures::vdisk("lvm-luks.img")).unwrap();
    let target = root.path().join("out");
    let (outcome, asked) = run(
        &manager(),
        Unpack::new(&image, &target),
        &[Reply::Password("secret")],
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 1);
    let volume = folder(&folder(&target, "Partition 1"), "ubuntu-lv – ext4");
    assert_eq!(
        fs::read(volume.join("README.TXT")).unwrap(),
        b"hello from LUKS and LVM\n"
    );
    assert!(volume.join("Docs").join("notes.txt").is_file());
    let (outcome, asked) = run(
        &manager(),
        TestArchive::new(&image),
        &[Reply::Password("secret")],
    );
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 1));
}

const FSCRYPT_PARTITION: &str = "linux – ext4 – 2 MiB";

fn fscrypt_image(root: &Path) -> PathBuf {
    let image = root.join("ext-fscrypt.img");
    fs::write(&image, fixtures::vdisk("ext-fscrypt.img")).unwrap();
    image
}

#[test]
fn encrypted_folders_ask_for_their_passphrase_and_ask_again_when_it_is_wrong() {
    if super::symlinks_missing(
        "encrypted_folders_ask_for_their_passphrase_and_ask_again_when_it_is_wrong",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let image = fscrypt_image(root.path());
    let target = root.path().join("out");
    let v2 = format!("{FSCRYPT_PARTITION}/v2");
    let (outcome, asked) = run(
        &manager(),
        Unpack::new(&image, &target).selected(vec![PathBuf::from(&v2)]),
        &[Reply::Password("wrong"), Reply::Password("correct horse")],
    );
    assert_eq!(outcome, Outcome::Ok);
    let location = skipped_folder(&image, &v2);
    assert_eq!(
        asked,
        [
            Asked {
                location: location.clone(),
                wrong: false,
                kind: Locked::Folder,
            },
            Asked {
                location,
                wrong: true,
                kind: Locked::Folder,
            },
        ]
    );
    let unpacked = target.join(&v2);
    assert_eq!(
        fs::read(unpacked.join("readme.txt")).unwrap(),
        b"secret v2\n"
    );
    assert_eq!(
        fs::read(unpacked.join("nested").join("deep.txt")).unwrap(),
        b"deep\n"
    );
    assert_eq!(fs::read(unpacked.join("big.bin")).unwrap().len(), 2100);
    assert_eq!(
        fs::read_link(unpacked.join("link")).unwrap(),
        Path::new("readme.txt")
    );
}

#[test]
fn skipped_encrypted_folders_are_reported_and_the_rest_is_tested() {
    let root = tempfile::tempdir().unwrap();
    let image = fscrypt_image(root.path());
    let shared = manager();
    // Every folder with a passphrase asks; the skipped ones are reported.
    let (outcome, asked) = run(
        &shared,
        TestArchive::new(&image),
        &[
            Reply::Skip,
            Reply::Password("login secret"),
            Reply::Skip,
            Reply::Skip,
        ],
    );
    assert!(
        asked.iter().all(|asked| asked.kind == Locked::Folder),
        "{asked:?}"
    );
    let folders: Vec<Location> = asked.iter().map(|asked| asked.location.clone()).collect();
    assert_eq!(folders.len(), 4, "{asked:?}");
    let skipped = skipped_of(&outcome);
    for (index, folder) in folders.iter().enumerate() {
        assert_eq!(
            skipped.contains(folder),
            index != 1,
            "{folder:?}: {skipped:?}"
        );
    }
    // The files of folders without a usable key are skipped, not failed.
    for name in ["nokey", "adiantum"] {
        let prefix = Path::new(FSCRYPT_PARTITION).join(name);
        assert!(
            skipped.iter().any(|location| matches!(location,
                Location::Archive { inner, .. } if inner.0.starts_with(&prefix) && inner.0 != prefix)),
            "{name}: {skipped:?}"
        );
    }
    // The unlocked one is remembered for the session.
    let (_, again) = run(&shared, TestArchive::new(&image), &[Reply::Skip; 3]);
    assert_eq!(again.len(), 3, "{again:?}");
    assert!(!again.iter().any(|asked| asked.location == folders[1]));
}

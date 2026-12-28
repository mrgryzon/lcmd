//! `BitLocker` volumes made by `fixtures/vdisk/bitlocker_make.py` (checked
//! with cryptsetup and dislocker, see the fixtures README) browsed through
//! `ArchiveVfs`: bare volumes and partitions of raw MBR and GPT disks ask for
//! their password (or recovery password), refuse wrong ones, open like
//! folders holding their FAT volume, and lock again when the passwords are
//! forgotten; those whose conversion is complete can be changed once
//! unlocked, those being encrypted or decrypted (or paused) stay read-only
//! with the reason; suspended volumes (clear key) open without a password
//! and stay read-only; volumes no password opens are diagnosed at once.

#[path = "support/vdisk_builder.rs"]
mod builder;
#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::Read;
use std::path::Path;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::keys;
use lcmd_formats::archive::vdisk::crypt::bitlocker;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::property::PropertyValue;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Location, ReadOnlyReason, Vfs, VfsCaps, VfsError};

const RECOVERY: &str = "111111-222222-333333-444444-555555-666666-077770-088880";

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

/// `inner` inside the folder `folder` of an archive (or inside the archive).
fn at_inside(folder: &Location, inner: &str) -> Location {
    match folder {
        Location::Archive {
            container,
            inner: path,
        } => Location::Archive {
            container: container.clone(),
            inner: ArchivePath(path.0.join(inner)),
        },
        other => at(other, inner),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    let mut names: Vec<String> = all
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// The password problem of `result`: (the location asked for, wrong).
fn password_problem<T: std::fmt::Debug>(result: Result<T, VfsError>) -> (Location, bool) {
    let error = result.unwrap_err();
    let problem = error
        .password()
        .unwrap_or_else(|| panic!("not a password error: {error}"));
    (problem.archive.clone(), problem.wrong)
}

fn check(vfs: &ArchiveVfs, location: &Location, password: &str) -> Result<(), VfsError> {
    vfs.check_password(location, &Password::new(password), &CancelToken::default())
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> Location {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    Location::Local(path)
}

/// The FAT volume inside every fixture, at `folder`: its files; writable
/// when `refusal` is `None`, else read-only for that reason.
fn assert_volume(vfs: &ArchiveVfs, folder: &Location, refusal: Option<&str>) {
    assert_eq!(
        names(vfs, folder).unwrap(),
        ["BIG.TXT", "Docs", "README.TXT"]
    );
    assert_eq!(
        read_all(vfs, &at_inside(folder, "README.TXT")),
        b"hello from BitLocker\n"
    );
    assert_eq!(
        read_all(vfs, &at_inside(folder, "Docs/notes.txt")),
        b"an encrypted note\n"
    );
    let big: Vec<u8> = (1..=2000_u32)
        .flat_map(|number| format!("{number}\n").into_bytes())
        .collect();
    assert_eq!(read_all(vfs, &at_inside(folder, "BIG.TXT")), big);
    // Its files count as encrypted (no thumbnails of them, for instance).
    assert!(vfs.is_encrypted_member(&at_inside(folder, "README.TXT")));
    let info = vfs.info(folder);
    match refusal {
        None => {
            assert_eq!(info.read_only, None, "{folder}");
            assert!(info.caps.contains(VfsCaps::WRITE), "{folder}");
        }
        Some(reason) => {
            assert!(
                matches!(info.read_only, Some(ReadOnlyReason::Image(message)) if message == reason),
                "{folder}: {:?}",
                info.read_only
            );
            assert!(!info.caps.contains(VfsCaps::WRITE), "{folder}");
        }
    }
}

/// Asks, refuses a wrong password, unlocks with `password`, browses, and
/// locks again after forgetting: for the encrypted folder `folder` whose
/// password is that of `locked`.
fn unlock_and_browse(
    vfs: &ArchiveVfs,
    folder: &Location,
    locked: &Location,
    password: &str,
    refusal: Option<&str>,
) {
    assert_eq!(
        password_problem(names(vfs, folder)),
        (locked.clone(), false)
    );
    assert_eq!(
        password_problem(check(vfs, locked, "wrong")),
        (locked.clone(), true)
    );
    assert!(!vfs.has_password(locked));
    check(vfs, locked, password).unwrap();
    assert!(vfs.has_password(locked));
    assert_volume(vfs, folder, refusal);
    vfs.forget_passwords();
    assert_eq!(
        password_problem(names(vfs, folder)),
        (locked.clone(), false)
    );
}

#[test]
fn bare_bitlocker_volumes_open_with_a_password_or_recovery_password() {
    let dir = tempfile::tempdir().unwrap();
    for (name, stored, password, refusal) in [
        ("usb.img", "bitlocker-xts128.img", "secret", None),
        ("partition.raw", "bitlocker-xts128.img", RECOVERY, None),
        ("elephant.img", "bitlocker-elephant256.img", "secret", None),
        (
            "partial.img",
            "bitlocker-xts256-partial.img",
            "secret",
            Some(bitlocker::ENCRYPTING_WRITE_MESSAGE),
        ),
        (
            "paused.img",
            "bitlocker-elephant128-partial.img",
            "secret",
            Some(bitlocker::PAUSED_WRITE_MESSAGE),
        ),
        ("togo.img", "bitlocker-cbc128-togo.img", "secret", None),
    ] {
        let vfs = ArchiveVfs::default();
        let image = write(dir.path(), name, &fixtures::vdisk(stored));
        // Recognised by content, whatever the name.
        assert!(lcmd_formats::archive::is_archive_file(
            name,
            Some(&dir.path().join(name))
        ));
        unlock_and_browse(&vfs, &at(&image, ""), &image, password, refusal);
        // A remembered password unlocks without asking.
        vfs.remember_password(&image, Password::new(password));
        assert_volume(&vfs, &at(&image, ""), refusal);
        assert_eq!(
            vfs.volume_label(&image, &CancelToken::default())
                .unwrap()
                .as_deref(),
            Some("BITLOCKER"),
            "{name}"
        );
    }
}

/// The only folder at the root of `image`.
fn partition(vfs: &ArchiveVfs, image: &Location) -> Location {
    let names = names(vfs, &at(image, "")).unwrap();
    assert_eq!(names.len(), 1, "{names:?}");
    at(image, &names[0])
}

#[test]
fn bitlocker_partitions_of_mbr_and_gpt_disks_ask_for_their_password() {
    let dir = tempfile::tempdir().unwrap();
    let xts = fixtures::vdisk("bitlocker-xts128.img");
    let cbc = fixtures::vdisk("bitlocker-cbc256-partial.img");
    let mbr = builder::MbrDisk::new().primary(0x07, 2048, &xts).build();
    let gpt = builder::GptDisk::new()
        .partition(builder::BASIC_DATA, "stick", &cbc)
        .build();
    for (name, bytes, folder, refusal) in [
        (
            "mbr.img",
            &mbr.bytes,
            "Partition 1 – BitLocker – 240 KiB",
            None,
        ),
        (
            "gpt.img",
            &gpt.bytes,
            "stick – BitLocker – 240 KiB",
            Some(bitlocker::DECRYPTING_WRITE_MESSAGE),
        ),
    ] {
        let vfs = ArchiveVfs::default();
        let image = write(dir.path(), name, bytes);
        let folder_location = partition(&vfs, &image);
        assert_eq!(folder_location, at(&image, folder), "{name}");
        let mut root = Vec::new();
        vfs.read_dir(&at(&image, ""), &CancelToken::default(), &mut |chunk| {
            root.extend(chunk);
        })
        .unwrap();
        assert_eq!(
            root[0].property(keys::FILE_SYSTEM),
            Some(PropertyValue::Text("encrypted (BitLocker)".into())),
            "{name}"
        );
        unlock_and_browse(&vfs, &folder_location, &folder_location, "secret", refusal);
    }
}

#[test]
fn suspended_volumes_open_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let clear = fixtures::vdisk("bitlocker-cbc128-clear.img");
    let mbr = builder::MbrDisk::new().primary(0x0C, 2048, &clear).build();
    let vfs = ArchiveVfs::default();
    let bare = write(dir.path(), "stick.img", &clear);
    let suspended = Some(bitlocker::SUSPENDED_WRITE_MESSAGE);
    assert_volume(&vfs, &at(&bare, ""), suspended);
    assert!(!vfs.has_password(&bare));
    let image = write(dir.path(), "disk.img", &mbr.bytes);
    let folder = partition(&vfs, &image);
    assert_volume(&vfs, &folder, suspended);
    // Forgetting the passwords changes nothing.
    vfs.forget_passwords();
    assert_volume(&vfs, &folder, suspended);
    // Changes are refused with the reason, and change nothing.
    assert!(vfs.create_dir(&at_inside(&folder, "New")).is_err());
    assert!(std::fs::read(dir.path().join("disk.img")).unwrap() == mbr.bytes);
}

#[test]
fn wrong_passwords_never_unlock_and_cancelling_stops_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(
        dir.path(),
        "vault.img",
        &fixtures::vdisk("bitlocker-xts128.img"),
    );
    let vfs = ArchiveVfs::default();
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        vfs.check_password(&image, &Password::new("secret"), &cancel),
        Err(VfsError::Cancelled)
    ));
    assert!(!vfs.has_password(&image));
    let other = "111111-222222-333333-444444-555555-666666-077770-000000";
    for wrong in ["", "secret ", other] {
        assert_eq!(
            password_problem(check(&vfs, &image, wrong)),
            (image.clone(), true),
            "{wrong}"
        );
    }
}

/// `bytes` (the clear key fixture) with only TPM protectors: the protection
/// type of every VMK entry of the three metadata blocks changed, their CRCs
/// redone.
fn tpm_only(mut bytes: Vec<u8>) -> Vec<u8> {
    let le64 = |bytes: &[u8], at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let le16 =
        |bytes: &[u8], at: usize| usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    for index in 0..3 {
        // BitLocker To Go: the metadata offsets at 0x1B8.
        let block = usize::try_from(le64(&bytes, 0x1B8 + 8 * index)).unwrap();
        let size = u32::from_le_bytes(bytes[block + 64..block + 68].try_into().unwrap()) as usize;
        let mut entry = block + 112;
        while entry < block + 64 + size && le16(&bytes, entry) != 0 {
            if le16(&bytes, entry + 2) == 2 {
                bytes[entry + 34..entry + 36].copy_from_slice(&0x0100_u16.to_le_bytes());
            }
            entry += le16(&bytes, entry);
        }
        let checked = le16(&bytes, block + 8) * 16;
        let crc = builder::crc32(&bytes[block..block + checked]);
        bytes[block + checked + 4..block + checked + 8].copy_from_slice(&crc.to_le_bytes());
    }
    bytes
}

/// A volume no password opens (only a TPM protector) says why at once, with
/// its diagnosis, without asking for a password.
#[test]
fn volumes_without_a_usable_protector_are_diagnosed_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let tpm = tpm_only(fixtures::vdisk("bitlocker-cbc128-clear.img"));
    let gpt = builder::GptDisk::new()
        .partition(builder::BASIC_DATA, "", &tpm)
        .build();
    let vfs = ArchiveVfs::default();
    let image = write(dir.path(), "gpt.img", &gpt.bytes);
    let folder = partition(&vfs, &image);
    let error = names(&vfs, &folder).unwrap_err();
    assert!(error.password().is_none(), "{error}");
    let diagnosis = error.diagnosis().expect("a diagnosis");
    assert_eq!(
        diagnosis.category,
        lcmd_formats::archive::vdisk::Category::Encrypted
    );
    assert_eq!(diagnosis.file_system, Some("BitLocker"));
    assert!(diagnosis.message.contains("TPM"), "{}", diagnosis.message);
    assert_eq!(diagnosis.items.len(), 1, "{:?}", diagnosis.items);
    assert_eq!(diagnosis.items[0].value.as_deref(), Some("0x0100 (TPM)"));
    assert!(
        diagnosis
            .facts
            .iter()
            .any(|fact| fact.label == "Key protectors" && fact.value == "TPM"),
        "{:?}",
        diagnosis.facts
    );
}

#[test]
fn image_summaries_describe_locked_volumes_without_a_password() {
    use lcmd_formats::archive::summary::{ImageSummary, SummaryInput, summarize};
    let xts = fixtures::vdisk("bitlocker-xts128.img");
    let gpt = builder::GptDisk::new()
        .partition(builder::BASIC_DATA, "vault", &xts)
        .build();
    for (name, bytes) in [("usb.img", &xts), ("disk.img", &gpt.bytes)] {
        let cancel = CancelToken::default();
        let input = SummaryInput {
            name,
            path: None,
            cancel: &cancel,
            max_contents: 10,
        };
        let Some(ImageSummary::Disk(summary)) =
            summarize(&mut std::io::Cursor::new(bytes), bytes.len() as u64, &input).unwrap()
        else {
            panic!("{name} is no disk image");
        };
        assert_eq!(summary.failure, None, "{name}");
        assert_eq!(summary.volumes.len(), 1, "{name}");
        let volume = &summary.volumes[0];
        assert_eq!(volume.file_system, "encrypted (BitLocker)", "{name}");
        assert_eq!(volume.unreadable, None, "{name}");
        let facts: Vec<(&str, &str)> = volume
            .encryption
            .iter()
            .map(|fact| (fact.label, fact.value.as_str()))
            .collect();
        assert!(
            facts.contains(&("Version", "Windows 7 or later")),
            "{facts:?}"
        );
        assert!(
            facts.contains(&("Encryption", "AES-XTS 128-bit")),
            "{facts:?}"
        );
        assert!(
            facts.contains(&("Key protectors", "password, recovery password")),
            "{facts:?}"
        );
    }
}

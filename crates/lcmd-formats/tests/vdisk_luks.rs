//! LUKS volumes encrypted by cryptsetup (`fixtures/vdisk/luks*`, see its
//! README) browsed through `ArchiveVfs`: bare LUKS images and LUKS partitions
//! of raw MBR and GPT disks and of a QCOW2 disk ask for their password, refuse
//! wrong ones, then open like folders holding their FAT volume; forgetting
//! the passwords locks them again.

#[path = "support/vdisk_builder.rs"]
mod builder;
#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/qcow2_builder.rs"]
#[allow(dead_code)]
mod qcow2;

use std::io::Read;
use std::path::Path;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::keys;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::property::PropertyValue;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Location, Vfs, VfsError};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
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

/// The FAT volume inside every fixture, at `folder`.
fn assert_volume(vfs: &ArchiveVfs, folder: &Location) {
    assert_eq!(names(vfs, folder).unwrap(), ["Docs", "README.TXT"]);
    assert_eq!(
        read_all(vfs, &at_inside(folder, "README.TXT")),
        b"hello from LUKS\n"
    );
    assert_eq!(
        read_all(vfs, &at_inside(folder, "Docs/notes.txt")),
        b"an encrypted note\n"
    );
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

/// Asks, refuses a wrong password, unlocks, browses, and locks again after
/// forgetting: for the encrypted folder `folder` whose password is that of
/// `locked` (the partition folder itself, or the image of a bare volume).
fn unlock_and_browse(vfs: &ArchiveVfs, folder: &Location, locked: &Location) {
    assert_eq!(
        password_problem(names(vfs, folder)),
        (locked.clone(), false)
    );
    assert_eq!(
        password_problem(check(vfs, locked, "wrong")),
        (locked.clone(), true)
    );
    assert!(!vfs.has_password(locked));
    check(vfs, locked, "secret").unwrap();
    assert!(vfs.has_password(locked));
    assert_volume(vfs, folder);
    // Its files count as encrypted (no thumbnails of them, for instance).
    assert!(vfs.is_encrypted_member(&at_inside(folder, "README.TXT")));
    vfs.forget_passwords();
    assert_eq!(
        password_problem(names(vfs, folder)),
        (locked.clone(), false)
    );
    // A remembered password unlocks without asking.
    vfs.remember_password(locked, Password::new("secret"));
    assert_volume(vfs, folder);
    assert!(vfs.is_encrypted_member(&at_inside(folder, "Docs/notes.txt")));
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> Location {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    Location::Local(path)
}

#[test]
fn bare_luks_images_ask_for_their_password() {
    let dir = tempfile::tempdir().unwrap();
    for (name, stored) in [
        ("luks1.luks", "luks1.img"),
        ("luks2-pbkdf2.img", "luks2-pbkdf2.img"),
        ("argon2.raw", "luks2-argon2id.img"),
        ("reencrypted.img", "luks2-reencrypted.img"),
    ] {
        let vfs = ArchiveVfs::default();
        let image = write(dir.path(), name, &fixtures::vdisk(stored));
        // Recognised by content, whatever the name.
        assert!(lcmd_formats::archive::is_archive_file(
            name,
            Some(&dir.path().join(name))
        ));
        unlock_and_browse(&vfs, &at(&image, ""), &image);
        // The volume label is the FAT label.
        assert_eq!(
            vfs.volume_label(&image, &CancelToken::default())
                .unwrap()
                .as_deref(),
            Some("LUKSVOL")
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
fn luks_partitions_of_raw_and_qcow2_disks_ask_for_their_password() {
    let dir = tempfile::tempdir().unwrap();
    let luks1 = fixtures::vdisk("luks1.img");
    let argon2 = fixtures::vdisk("luks2-argon2id.img");
    let pbkdf2 = fixtures::vdisk("luks2-pbkdf2.img");
    let mbr = builder::MbrDisk::new().primary(0x83, 2048, &luks1).build();
    let gpt = builder::GptDisk::new()
        .partition("0FC63DAF-8483-4772-8E79-3D69D8E477E4", "vault", &argon2)
        .build();
    let gpt_pbkdf2 = builder::GptDisk::new()
        .partition("CA7D7CCB-63ED-4C53-861C-1742536059CC", "home", &pbkdf2)
        .build();
    let qcow2 = qcow2::Qcow2::default().build(&gpt_pbkdf2.bytes);
    for (name, bytes, folder) in [
        ("mbr.img", &mbr.bytes, "Partition 1 – LUKS1 – 1.06 MiB"),
        ("gpt.img", &gpt.bytes, "vault – LUKS2 – 640 KiB"),
        ("gpt.qcow2", &qcow2.bytes, "home – LUKS2 – 576 KiB"),
    ] {
        let vfs = ArchiveVfs::default();
        let image = write(dir.path(), name, bytes);
        let folder_location = partition(&vfs, &image);
        assert_eq!(folder_location, at(&image, folder), "{name}");
        // The folder says what it is without a password.
        let mut root = Vec::new();
        vfs.read_dir(&at(&image, ""), &CancelToken::default(), &mut |chunk| {
            root.extend(chunk);
        })
        .unwrap();
        let version = if name == "mbr.img" { "LUKS1" } else { "LUKS2" };
        assert_eq!(
            root[0].property(keys::FILE_SYSTEM),
            Some(PropertyValue::Text(format!("encrypted ({version})").into())),
            "{name}"
        );
        unlock_and_browse(&vfs, &folder_location, &folder_location);
    }
}

#[test]
fn wrong_passwords_never_unlock_and_cancelling_stops_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(
        dir.path(),
        "vault.img",
        &fixtures::vdisk("luks2-pbkdf2.img"),
    );
    let vfs = ArchiveVfs::default();
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        vfs.check_password(&image, &Password::new("secret"), &cancel),
        Err(VfsError::Cancelled)
    ));
    assert!(!vfs.has_password(&image));
    for wrong in ["", "Secret", "secret "] {
        assert_eq!(
            password_problem(check(&vfs, &image, wrong)),
            (image.clone(), true)
        );
    }
    // A wrong remembered password is reported as wrong.
    vfs.remember_password(&image, Password::new("nope"));
    assert_eq!(
        password_problem(names(&vfs, &at(&image, ""))),
        (image.clone(), true)
    );
}

#[test]
fn image_summaries_show_locked_volumes_without_a_password() {
    use lcmd_formats::archive::summary::{ImageSummary, SummaryInput, summarize};
    let luks = fixtures::vdisk("luks2-argon2id.img");
    let gpt = builder::GptDisk::new()
        .partition("0FC63DAF-8483-4772-8E79-3D69D8E477E4", "vault", &luks)
        .build();
    for (name, bytes) in [("vault.luks", &luks), ("disk.img", &gpt.bytes)] {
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
        assert_eq!(
            summary.volumes[0].file_system, "encrypted (LUKS2)",
            "{name}"
        );
        assert_eq!(summary.volumes[0].unreadable, None, "{name}");
    }
}

/// A LUKS partition that cannot be opened with any password (here an
/// unsupported cipher) says why at once, with its diagnosis, without asking
/// for a password.
#[test]
fn unsupported_luks_partitions_are_diagnosed_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let mut luks1 = fixtures::vdisk("luks1.img");
    luks1[8..40].fill(0);
    luks1[8..15].copy_from_slice(b"twofish");
    let mbr = builder::MbrDisk::new().primary(0x83, 2048, &luks1).build();
    let vfs = ArchiveVfs::default();
    let image = write(dir.path(), "mbr.img", &mbr.bytes);
    let folder = partition(&vfs, &image);
    let error = names(&vfs, &folder).unwrap_err();
    assert!(error.password().is_none(), "{error}");
    let diagnosis = error.diagnosis().expect("a diagnosis");
    assert_eq!(
        diagnosis.category,
        lcmd_formats::archive::vdisk::Category::Encrypted
    );
    assert_eq!(diagnosis.file_system, Some("LUKS1"));
    assert!(
        diagnosis.message.contains("cipher"),
        "{}",
        diagnosis.message
    );
    assert!(
        diagnosis
            .facts
            .iter()
            .any(|fact| fact.value.contains("twofish")),
        "{:?}",
        diagnosis.facts
    );
}

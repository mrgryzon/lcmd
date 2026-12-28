//! Encrypted QCOW2 images made by qemu-img (`fixtures/vdisk/qcow2-*-gpt`, see
//! its README) browsed through `ArchiveVfs`: LUKS and legacy AES images ask
//! for the image's password, refuse wrong ones, then open like unencrypted
//! ones; the key is kept for the session until the passwords are forgotten;
//! summaries never ask; variants no password opens say why.

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::{Cursor, Read};
use std::path::Path;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk::{self, Category};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Location, ReadOnlyReason, Vfs, VfsCaps, VfsError};

/// The encrypted fixtures (password `secret`) and what their flags say.
const FIXTURES: [(&str, &str); 2] = [
    ("qcow2-luks-gpt.qcow2", "Encrypted (LUKS)"),
    ("qcow2-aes-gpt.qcow2", "Encrypted (AES, legacy)"),
];
/// The partition folder of every fixture.
const FOLDER: &str = "secret – FAT12 – 1008 KiB";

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

fn write(dir: &Path, name: &str, bytes: &[u8]) -> Location {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    Location::Local(path)
}

/// The partition and the files of every fixture, unlocked.
fn assert_contents(vfs: &ArchiveVfs, image: &Location) {
    assert_eq!(names(vfs, &at(image, "")).unwrap(), [FOLDER]);
    assert_eq!(
        names(vfs, &at(image, FOLDER)).unwrap(),
        ["Docs", "README.TXT"]
    );
    assert_eq!(
        read_all(vfs, &at(image, &format!("{FOLDER}/README.TXT"))),
        b"hello from an encrypted QCOW2\n"
    );
    assert_eq!(
        read_all(vfs, &at(image, &format!("{FOLDER}/Docs/notes.txt"))),
        b"an encrypted note\n"
    );
}

#[test]
fn encrypted_images_ask_for_the_password_and_open() {
    let dir = tempfile::tempdir().unwrap();
    for (name, _) in FIXTURES {
        let vfs = ArchiveVfs::default();
        let image = write(dir.path(), name, &fixtures::vdisk(name));
        assert!(lcmd_formats::archive::is_archive_file(
            name,
            Some(&dir.path().join(name))
        ));
        // The image itself asks (before its partition table can be read).
        assert_eq!(
            password_problem(names(&vfs, &at(&image, ""))),
            (image.clone(), false),
            "{name}"
        );
        for wrong in ["wrong", "", "Secret", "secret!"] {
            assert_eq!(
                password_problem(check(&vfs, &image, wrong)),
                (image.clone(), true),
                "{name}: {wrong:?}"
            );
        }
        assert!(!vfs.has_password(&image));
        check(&vfs, &image, "secret").unwrap();
        assert!(vfs.has_password(&image));
        assert_contents(&vfs, &image);
        // Its files count as encrypted (no thumbnails of them).
        let member = at(&image, &format!("{FOLDER}/README.TXT"));
        assert!(vfs.is_encrypted_member(&member), "{name}");
        // LUKS images are writable once unlocked (`vdisk_crypt_write.rs`);
        // the legacy AES encryption never, even though the partition is FAT.
        let folder = at(&image, FOLDER);
        let info = vfs.info(&folder);
        if name == "qcow2-aes-gpt.qcow2" {
            assert_eq!(
                info.read_only,
                Some(ReadOnlyReason::Image(
                    "Legacy AES-encrypted QCOW2 images are read-only (QEMU no longer writes them)"
                )),
                "{name}"
            );
            assert!(!info.caps.contains(VfsCaps::WRITE), "{name}");
            assert!(
                vfs.create_dir(&at(&image, &format!("{FOLDER}/new")))
                    .is_err()
            );
            assert_eq!(
                std::fs::read(dir.path().join(name)).unwrap(),
                fixtures::vdisk(name),
                "{name} unchanged"
            );
        } else {
            assert_eq!(info.read_only, None, "{name}");
            assert!(info.caps.contains(VfsCaps::WRITE), "{name}");
        }
        // The key stays for the session without the password, until every
        // password is forgotten.
        vfs.forget_password(&image);
        assert_contents(&vfs, &image);
        assert!(vfs.is_encrypted_member(&member), "{name}");
        vfs.forget_passwords();
        assert_eq!(
            password_problem(names(&vfs, &at(&image, ""))),
            (image.clone(), false),
            "{name}"
        );
        // A remembered password unlocks without asking.
        vfs.remember_password(&image, Password::new("secret"));
        assert_contents(&vfs, &image);
    }
}

#[test]
fn cancelling_stops_the_check_and_unlocks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for (name, _) in FIXTURES {
        let vfs = ArchiveVfs::default();
        let image = write(dir.path(), name, &fixtures::vdisk(name));
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(matches!(
            vfs.check_password(&image, &Password::new("secret"), &cancel),
            Err(VfsError::Cancelled)
        ));
        assert!(!vfs.has_password(&image));
        assert_eq!(
            password_problem(names(&vfs, &at(&image, ""))),
            (image.clone(), false)
        );
    }
}

#[test]
fn summaries_never_ask_for_the_password() {
    use lcmd_formats::archive::summary::{ImageSummary, SummaryInput, summarize};
    for (name, flag) in FIXTURES {
        let bytes = fixtures::vdisk(name);
        let cancel = CancelToken::default();
        let input = SummaryInput {
            name,
            path: None,
            cancel: &cancel,
            max_contents: 10,
        };
        let Some(ImageSummary::Disk(summary)) =
            summarize(&mut Cursor::new(&bytes), bytes.len() as u64, &input).unwrap()
        else {
            panic!("{name} is no disk image");
        };
        assert_eq!(summary.failure, None, "{name}");
        assert_eq!(summary.virtual_size, Some(2 << 20), "{name}");
        assert!(summary.volumes.is_empty(), "{name}");
        assert_eq!(summary.container.notes, [flag], "{name}");
        assert_eq!(summary.container.block_bytes, Some(4096), "{name}");
    }
}

/// Opens `bytes` (an edited fixture) and returns the diagnosis of the error,
/// which must come before any password is asked for.
fn refusal(dir: &Path, bytes: &[u8]) -> lcmd_formats::archive::vdisk::VolumeDiagnosis {
    let vfs = ArchiveVfs::default();
    let image = write(dir, "edited.qcow2", bytes);
    let error = names(&vfs, &at(&image, "")).unwrap_err();
    assert!(error.password().is_none(), "{error}");
    (**error
        .diagnosis()
        .unwrap_or_else(|| panic!("no diagnosis: {error}")))
    .clone()
}

fn set_be32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Where the full disk encryption header extension of `bytes` is (its type).
fn crypto_extension(bytes: &[u8]) -> usize {
    let mut at = u32::from_be_bytes(bytes[100..104].try_into().unwrap()) as usize;
    loop {
        let kind = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let len = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        assert_ne!(kind, 0, "no encryption header extension");
        if kind == 0x0537_BE77 {
            return at;
        }
        at += 8 + len.div_ceil(8) * 8;
    }
}

#[test]
fn unsupported_variants_are_diagnosed_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let luks = fixtures::vdisk("qcow2-luks-gpt.qcow2");
    let aes = fixtures::vdisk("qcow2-aes-gpt.qcow2");
    let item = |diagnosis: &vdisk::VolumeDiagnosis, name: &str| {
        diagnosis
            .items
            .iter()
            .find(|item| item.name.starts_with(name))
            .and_then(|item| item.value.clone())
    };

    // An unknown crypt method.
    let mut bytes = aes.clone();
    set_be32(&mut bytes, 32, 3);
    let diagnosis = refusal(dir.path(), &bytes);
    assert_eq!(diagnosis.category, Category::Encrypted);
    assert_eq!(item(&diagnosis, "crypt_method").as_deref(), Some("3"));
    assert!(diagnosis.message.contains("encryption method"));

    // LUKS without its header extension (its type changed to an unknown one).
    let mut bytes = luks.clone();
    let extension = crypto_extension(&bytes);
    set_be32(&mut bytes, extension, 0x1234_5678);
    let diagnosis = refusal(dir.path(), &bytes);
    assert_eq!(diagnosis.category, Category::Encrypted);
    assert!(diagnosis.message.contains("missing or damaged"));
    assert!(diagnosis.items[0].name.contains("missing"));

    // A header extension pointing outside the image.
    let mut bytes = luks.clone();
    let extension = crypto_extension(&bytes);
    bytes[extension + 8..extension + 16].copy_from_slice(&(1_u64 << 40).to_be_bytes());
    let diagnosis = refusal(dir.path(), &bytes);
    assert_eq!(
        item(&diagnosis, "full disk encryption header offset").as_deref(),
        Some("0x10000000000")
    );

    // A LUKS cipher no password can open: refused with the header's facts.
    let mut bytes = luks.clone();
    let extension = crypto_extension(&bytes);
    let header = usize::try_from(be64(&bytes, extension + 8)).unwrap();
    bytes[header + 8..header + 40].fill(0);
    bytes[header + 8..header + 15].copy_from_slice(b"twofish");
    let diagnosis = refusal(dir.path(), &bytes);
    assert_eq!(diagnosis.category, Category::Encrypted);
    assert!(
        diagnosis.message.contains("cipher"),
        "{}",
        diagnosis.message
    );
    assert!(
        diagnosis
            .facts
            .iter()
            .any(|fact| fact.label == "Cipher" && fact.value == "twofish"),
        "{:?}",
        diagnosis.facts
    );

    // A backing file is not a refusal: the overlay asks for its password
    // like any encrypted image (its chain is resolved once it is unlocked).
    let mut bytes = aes.clone();
    let name = b"base.qcow2";
    bytes[600..600 + name.len()].copy_from_slice(name);
    bytes[8..16].copy_from_slice(&600_u64.to_be_bytes());
    set_be32(&mut bytes, 16, u32::try_from(name.len()).unwrap());
    let image = write(dir.path(), "overlay.qcow2", &bytes);
    let error = names(&ArchiveVfs::default(), &at(&image, "")).unwrap_err();
    assert!(error.password().is_some(), "{error}");

    // A compressed cluster: QEMU never writes them into encrypted images.
    for source in [&luks, &aes] {
        let mut bytes = source.clone();
        let l1 = usize::try_from(be64(&bytes, 40)).unwrap();
        let l2 = usize::try_from(be64(&bytes, l1) & 0x00FF_FFFF_FFFF_FE00).unwrap();
        let entry = be64(&bytes, l2);
        assert_ne!(entry, 0, "the first cluster is allocated");
        bytes[l2..l2 + 8].copy_from_slice(&(entry | 1 << 62).to_be_bytes());
        let diagnosis = refusal(dir.path(), &bytes);
        assert!(
            diagnosis.message.contains("compressed clusters"),
            "{}",
            diagnosis.message
        );
        assert_eq!(
            item(&diagnosis, "compressed cluster").as_deref(),
            Some("guest offset 0x0")
        );
    }
}

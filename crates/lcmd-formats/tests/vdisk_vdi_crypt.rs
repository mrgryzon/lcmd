//! VDI images encrypted as `VirtualBox` encrypts them (`fixtures/vdisk/vdi-*`
//! and `vdi-crypt.vbox`, made by `vdi_crypt.py`, see its README) browsed
//! through `ArchiveVfs`: with the machine file next to the image or one
//! folder up they ask for the image's password, refuse wrong ones, then open
//! like unencrypted ones; the key is kept for the session until the
//! passwords are forgotten; summaries never ask; machine files that say the
//! image is encrypted without a key store are diagnosed.

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::Read;
use std::path::Path;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk::Category;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Location, Vfs, VfsCaps, VfsError};

/// The encrypted fixtures (password `secret`) and what their flags say.
const FIXTURES: [(&str, &str); 2] = [
    ("vdi-xts256.vdi", "Encrypted (AES-XTS-256)"),
    ("vdi-xts128.vdi", "Encrypted (AES-XTS-128)"),
];
const VBOX: &str = "vdi-crypt.vbox";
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

fn write(path: &Path, bytes: &[u8]) -> Location {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    Location::Local(path.to_path_buf())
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
        b"hello from an encrypted VDI\n"
    );
    assert_eq!(
        read_all(vfs, &at(image, &format!("{FOLDER}/Docs/notes.txt"))),
        b"an encrypted note\n"
    );
}

#[test]
fn encrypted_images_ask_for_the_password_and_open() {
    let dir = tempfile::tempdir().unwrap();
    // The machine file next to the images, and one folder up.
    write(&dir.path().join("VM").join(VBOX), &fixtures::vdisk(VBOX));
    for folder in ["VM", "VM/Disks"] {
        for (name, _) in FIXTURES {
            let vfs = ArchiveVfs::default();
            let path = dir.path().join(folder).join(name);
            let image = write(&path, &fixtures::vdisk(name));
            assert!(lcmd_formats::archive::is_archive_file(name, Some(&path)));
            // The image itself asks (before its partition table can be read).
            assert_eq!(
                password_problem(names(&vfs, &at(&image, ""))),
                (image.clone(), false),
                "{folder}/{name}"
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
            // Writable once unlocked (`vdisk_crypt_write.rs`).
            let info = vfs.info(&at(&image, FOLDER));
            assert_eq!(info.read_only, None, "{name}");
            assert!(info.caps.contains(VfsCaps::WRITE), "{name}");
            assert_eq!(std::fs::read(&path).unwrap(), fixtures::vdisk(name));
            // The key stays for the session without the password, until
            // every password is forgotten.
            vfs.forget_password(&image);
            assert_contents(&vfs, &image);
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
}

#[test]
fn cancelling_stops_the_check_and_unlocks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join(VBOX), &fixtures::vdisk(VBOX));
    for (name, _) in FIXTURES {
        let vfs = ArchiveVfs::default();
        let image = write(&dir.path().join(name), &fixtures::vdisk(name));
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
fn without_the_machine_file_the_image_shows_no_partitions() {
    let dir = tempfile::tempdir().unwrap();
    let (name, _) = FIXTURES[0];
    let vfs = ArchiveVfs::default();
    let image = write(&dir.path().join(name), &fixtures::vdisk(name));
    // No password is asked for: the image does not say it is encrypted.
    match names(&vfs, &at(&image, "")) {
        Ok(names) => assert!(!names.contains(&FOLDER.to_owned()), "{names:?}"),
        Err(error) => assert!(error.password().is_none(), "{error}"),
    }
}

#[test]
fn summaries_never_ask_for_the_password() {
    use lcmd_formats::archive::summary::{ImageSummary, SummaryInput, summarize};
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join(VBOX), &fixtures::vdisk(VBOX));
    for (name, flag) in FIXTURES {
        let bytes = fixtures::vdisk(name);
        let path = dir.path().join(name);
        write(&path, &bytes);
        let cancel = CancelToken::default();
        let input = SummaryInput {
            name,
            path: Some(&path),
            cancel: &cancel,
            max_contents: 10,
        };
        let Some(ImageSummary::Disk(summary)) = summarize(
            &mut std::io::Cursor::new(&bytes),
            bytes.len() as u64,
            &input,
        )
        .unwrap() else {
            panic!("{name} is no disk image");
        };
        assert_eq!(summary.failure, None, "{name}");
        assert_eq!(summary.virtual_size, Some(2 << 20), "{name}");
        assert!(summary.volumes.is_empty(), "{name}");
        assert_eq!(summary.container.notes, [flag], "{name}");
    }
}

#[test]
fn a_registration_without_its_key_store_is_diagnosed() {
    let dir = tempfile::tempdir().unwrap();
    let vbox = String::from_utf8(fixtures::vdisk(VBOX)).unwrap();
    // Drop the key stores, keep the key ids.
    let edited: String = vbox
        .lines()
        .filter(|line| !line.contains("CRYPT/KeyStore"))
        .flat_map(|line| [line, "\n"])
        .collect();
    write(&dir.path().join(VBOX), edited.as_bytes());
    let (name, _) = FIXTURES[0];
    let vfs = ArchiveVfs::default();
    let image = write(&dir.path().join(name), &fixtures::vdisk(name));
    let error = names(&vfs, &at(&image, "")).unwrap_err();
    assert!(error.password().is_none(), "{error}");
    let diagnosis = error
        .diagnosis()
        .unwrap_or_else(|| panic!("no diagnosis: {error}"));
    assert_eq!(diagnosis.category, Category::Encrypted);
    assert!(
        diagnosis.message.contains("key store"),
        "{}",
        diagnosis.message
    );
    assert!(
        diagnosis
            .facts
            .iter()
            .any(|fact| fact.label == "Key store" && fact.value == VBOX)
    );

    // A damaged key store: diagnosed too, before any password.
    let damaged = vbox.replacen("U0NORQAB", "U0NORQAC", 1);
    write(&dir.path().join(VBOX), damaged.as_bytes());
    let vfs = ArchiveVfs::default();
    let error = names(&vfs, &at(&image, "")).unwrap_err();
    assert!(error.password().is_none(), "{error}");
    let diagnosis = error.diagnosis().unwrap();
    assert_eq!(diagnosis.category, Category::Encrypted);
    assert!(
        diagnosis
            .items
            .iter()
            .any(|item| item.name == "u16Version" && item.value.as_deref() == Some("0x0200")),
        "{:?}",
        diagnosis.items
    );
}

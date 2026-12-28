//! Encrypted ZIP archives, decrypted by the `zip` crate itself (`ZipCrypto` and
//! AES-128/192/256). The archives are written by the same crate at test time.

use std::fs;
use std::io::{Read, Write};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Location, PasswordError, Vfs, VfsError};
use zip::unstable::write::FileOptionsExt as _;

#[derive(Clone, Copy, Debug)]
enum Encryption {
    ZipCrypto,
    Aes(zip::AesMode),
}

const ALL: [Encryption; 4] = [
    Encryption::ZipCrypto,
    Encryption::Aes(zip::AesMode::Aes128),
    Encryption::Aes(zip::AesMode::Aes192),
    Encryption::Aes(zip::AesMode::Aes256),
];

fn zip_bytes(encryption: Option<Encryption>, password: &str, members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in members {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let options = match encryption {
            None => options,
            Some(Encryption::ZipCrypto) => options
                .with_deprecated_encryption(password.as_bytes())
                .unwrap(),
            Some(Encryption::Aes(mode)) => options.with_aes_encryption(mode, password),
        };
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn read_all(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<u8>, VfsError> {
    let mut reader = vfs.open_read(location)?;
    let mut out = Vec::new();
    reader
        .read_to_end(&mut out)
        .map_err(|error| VfsError::from_io(location, error))?;
    Ok(out)
}

fn names(vfs: &ArchiveVfs, location: &Location) -> Vec<String> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })
    .unwrap();
    let mut names: Vec<_> = all
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn every_zip_encryption_reads_with_the_right_password_only() {
    let data = b"encrypted zip content\n".repeat(300);
    for encryption in ALL {
        let dir = scratch();
        let path = dir.path().join("enc.zip");
        fs::write(
            &path,
            zip_bytes(
                Some(encryption),
                "right",
                &[("a.txt", &data), ("empty.txt", b"")],
            ),
        )
        .unwrap();
        let vfs = ArchiveVfs::default();
        let container = Location::local(&path);
        // Names are not encrypted: listed without a password.
        assert_eq!(names(&vfs, &at(&container, "")), ["a.txt", "empty.txt"]);
        let member = at(&container, "a.txt");
        assert!(vfs.is_encrypted_member(&member));
        assert_eq!(vfs.needs_password(&member), Some(container.clone()));
        let error = read_all(&vfs, &member).unwrap_err();
        assert_eq!(
            error.password(),
            Some(&PasswordError::required(&container)),
            "{encryption:?}: {error}"
        );
        let cancel = CancelToken::default();
        let error = vfs
            .check_password(&container, &Password::new("wrong"), &cancel)
            .unwrap_err();
        assert_eq!(
            error.password(),
            Some(&PasswordError::wrong(&container)),
            "{encryption:?}: {error}"
        );
        assert!(!vfs.has_password(&container));
        vfs.remember_password(&container, Password::new("wrong"));
        let error = read_all(&vfs, &member).unwrap_err();
        assert_eq!(
            error.password(),
            Some(&PasswordError::wrong(&container)),
            "{encryption:?}: {error}"
        );
        vfs.check_password(&container, &Password::new("right"), &cancel)
            .unwrap();
        assert_eq!(vfs.needs_password(&member), None);
        assert_eq!(read_all(&vfs, &member).unwrap(), data, "{encryption:?}");
        assert_eq!(read_all(&vfs, &at(&container, "empty.txt")).unwrap(), b"");
        // Seeking re-opens the member with the same password.
        let mut reader = vfs.open_read(&member).unwrap();
        let mut head = [0_u8; 9];
        reader.read_exact(&mut head).unwrap();
        std::io::Seek::seek(&mut reader, std::io::SeekFrom::Start(0)).unwrap();
        let mut again = [0_u8; 9];
        reader.read_exact(&mut again).unwrap();
        assert_eq!(head, again);
        assert_eq!(&head, b"encrypted");
    }
}

/// A password other than `password` that passes the one-byte `ZipCrypto` check of
/// the first member of the archive `bytes`.
fn false_positive(bytes: &[u8], password: &str) -> String {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..100_000)
        .map(|n| format!("guess-{n}"))
        .find(|guess| guess != password && zip.by_index_decrypt(0, guess.as_bytes()).is_ok())
        .expect("a password passing the check byte")
}

#[test]
fn a_zipcrypto_false_positive_is_a_wrong_password_not_garbage() {
    let data = b"only the right password shows this\n".repeat(50);
    let bytes = zip_bytes(Some(Encryption::ZipCrypto), "right", &[("a.txt", &data)]);
    let guess = false_positive(&bytes, "right");
    let dir = scratch();
    let path = dir.path().join("legacy.zip");
    fs::write(&path, &bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let member = at(&container, "a.txt");
    // The check reads the member to its end: the CRC refuses the guess.
    let error = vfs
        .check_password(&container, &Password::new(&guess), &CancelToken::default())
        .unwrap_err();
    assert_eq!(
        error.password(),
        Some(&PasswordError::wrong(&container)),
        "{error}"
    );
    // A reader never hands out the garbage: what it returns before failing is a
    // prefix that is held back until the end is verified.
    vfs.remember_password(&container, Password::new(&guess));
    let mut reader = vfs.open_read(&member).unwrap();
    let mut out = Vec::new();
    let error = reader.read_to_end(&mut out).unwrap_err();
    assert_eq!(
        PasswordError::of_io(&error),
        Some(&PasswordError::wrong(&container)),
        "{error}"
    );
    assert!(out.len() < data.len(), "the last chunk is withheld");
}

#[test]
fn tampered_aes_data_fails_its_authentication() {
    let data = b"authenticated content\n".repeat(400);
    let mut bytes = zip_bytes(
        Some(Encryption::Aes(zip::AesMode::Aes256)),
        "right",
        &[("a.txt", &data)],
    );
    // Flip a byte inside the encrypted data (after the local header, salt and
    // password verifier).
    let local_header = 30 + "a.txt".len() + 11;
    bytes[local_header + 16 + 2 + 20] ^= 0x55;
    let dir = scratch();
    let path = dir.path().join("tampered.zip");
    fs::write(&path, &bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    vfs.remember_password(&container, Password::new("right"));
    let error = read_all(&vfs, &at(&container, "a.txt")).unwrap_err();
    assert!(error.password().is_some(), "{error}");
}

#[test]
fn passwords_are_remembered_per_archive_until_it_changes_or_is_forgotten() {
    let dir = scratch();
    let one = dir.path().join("one.zip");
    let two = dir.path().join("two.zip");
    let bytes = zip_bytes(
        Some(Encryption::Aes(zip::AesMode::Aes256)),
        "pw",
        &[("a", b"a")],
    );
    fs::write(&one, &bytes).unwrap();
    fs::write(&two, &bytes).unwrap();
    let (one, two) = (Location::local(&one), Location::local(&two));
    let vfs = ArchiveVfs::default();
    vfs.remember_password(&one, Password::new("pw"));
    assert!(vfs.has_password(&one));
    assert!(!vfs.has_password(&two), "per archive");
    // Clones of the VFS (the registry's) share the passwords.
    assert!(vfs.clone().has_password(&one));
    // A changed archive (other size or time) forgets it.
    let Location::Local(path) = &one else {
        unreachable!()
    };
    fs::write(
        path,
        zip_bytes(Some(Encryption::ZipCrypto), "pw", &[("a", b"longer")]),
    )
    .unwrap();
    assert!(!vfs.has_password(&one));
    vfs.remember_password(&one, Password::new("pw"));
    vfs.remember_password(&two, Password::new("pw"));
    vfs.forget_password(&one);
    assert!(!vfs.has_password(&one) && vfs.has_password(&two));
    vfs.forget_passwords();
    assert!(!vfs.has_password(&two));
}

#[test]
fn nested_encrypted_archives_ask_for_each_password() {
    let inner = zip_bytes(
        Some(Encryption::Aes(zip::AesMode::Aes256)),
        "inner-pw",
        &[("deep.txt", b"deep secret\n")],
    );
    let outer = zip_bytes(
        Some(Encryption::ZipCrypto),
        "outer-pw",
        &[("inner.zip", &inner), ("note.txt", b"note\n")],
    );
    let dir = scratch();
    let path = dir.path().join("outer.zip");
    fs::write(&path, outer).unwrap();
    let vfs = ArchiveVfs::default();
    let outer = Location::local(&path);
    let inner = at(&outer, "inner.zip");
    let deep = at(&inner, "deep.txt");
    // Listing the inner archive reads it out of the outer one: the outer password.
    let mut sink = |_| {};
    let error = vfs
        .read_dir(&at(&inner, ""), &CancelToken::default(), &mut sink)
        .unwrap_err();
    assert_eq!(
        error.password(),
        Some(&PasswordError::required(&outer)),
        "{error}"
    );
    vfs.check_password(&outer, &Password::new("outer-pw"), &CancelToken::default())
        .unwrap();
    assert_eq!(names(&vfs, &at(&inner, "")), ["deep.txt"]);
    // The inner archive has its own password.
    assert_eq!(vfs.needs_password(&deep), Some(inner.clone()));
    let error = read_all(&vfs, &deep).unwrap_err();
    assert_eq!(
        error.password(),
        Some(&PasswordError::required(&inner)),
        "{error}"
    );
    let error = vfs
        .check_password(&inner, &Password::new("outer-pw"), &CancelToken::default())
        .unwrap_err();
    assert_eq!(
        error.password(),
        Some(&PasswordError::wrong(&inner)),
        "{error}"
    );
    vfs.check_password(&inner, &Password::new("inner-pw"), &CancelToken::default())
        .unwrap();
    assert_eq!(read_all(&vfs, &deep).unwrap(), b"deep secret\n");
}

#[test]
fn unencrypted_zip_members_need_no_password() {
    let dir = scratch();
    let path = dir.path().join("plain.zip");
    fs::write(&path, zip_bytes(None, "", &[("a.txt", b"plain")])).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let member = at(&container, "a.txt");
    assert_eq!(read_all(&vfs, &member).unwrap(), b"plain");
    assert!(!vfs.is_encrypted_member(&member));
    assert_eq!(vfs.needs_password(&member), None);
    // Nothing to check: any password is accepted (and harmless).
    vfs.check_password(&container, &Password::new("x"), &CancelToken::default())
        .unwrap();
}

#[test]
fn passwords_never_show_in_debug_output_or_errors() {
    let dir = scratch();
    let path = dir.path().join("enc.zip");
    fs::write(
        &path,
        zip_bytes(Some(Encryption::ZipCrypto), "hunter2-zip", &[("a", b"a")]),
    )
    .unwrap();
    let container = Location::local(&path);
    let vfs = ArchiveVfs::default();
    vfs.remember_password(&container, Password::new("hunter2-zip"));
    assert!(!format!("{vfs:?}").contains("hunter2"));
    assert!(!format!("{:?}", Password::new("hunter2-zip")).contains("hunter2"));
    vfs.remember_password(&container, Password::new("hunter2-bad"));
    let error = read_all(&vfs, &at(&container, "a")).unwrap_err();
    assert!(!error.to_string().contains("hunter2"), "{error}");
    assert!(!format!("{error:?}").contains("hunter2"), "{error:?}");
}

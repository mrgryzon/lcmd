//! fscrypt folders of the `ext-fscrypt.img` fixture (`fscrypt_make.py`): locked
//! folders, unlocking with the passphrases of a custom and a login protector,
//! names, links and contents as the source tree, no-key names, refusals.
#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read};

use super::*;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::archive::vdisk::crypt::UnlockError;
use crate::archive::vdisk::test_fixtures as fixtures;

pub(super) const CUSTOM: &[u8] = b"correct horse";
pub(super) const LOGIN: &[u8] = b"login secret";
/// The folders and the passphrase that unlocks each.
pub(super) const LOCKED: &[(&str, &[u8])] = &[
    ("v1", CUSTOM),
    ("v2", CUSTOM),
    ("lblk64", LOGIN),
    ("lblk32", CUSTOM),
];
pub(super) const LONG: &str = "a-long-name-that-takes-several-aes-blocks-when-encrypted.txt";

/// The ext4 volume of the fixture (partition 1, 1–3 MiB).
pub(super) fn volume() -> Vec<u8> {
    fixtures::vdisk("ext-fscrypt.img")[1 << 20..3 << 20].to_vec()
}

pub(super) fn big() -> Vec<u8> {
    (0..2100_u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn limits() -> ScanLimits {
    ScanLimits {
        max_entries: 1000,
        max_depth: 32,
    }
}

pub(super) fn scan_all(fs: &dyn VolumeFs, volume: &[u8]) -> Result<Vec<VolumeEntry>, DiskError> {
    let mut entries = Vec::new();
    fs.scan(
        &mut Cursor::new(volume),
        limits(),
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )?;
    Ok(entries)
}

fn read(fs: &dyn VolumeFs, volume: &[u8], entry: &VolumeEntry) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    fs.open_file(
        Box::new(Cursor::new(volume.to_vec())),
        entry.file,
        entry.size,
    )?
    .read_to_end(&mut out)?;
    Ok(out)
}

fn find<'a>(entries: &'a [VolumeEntry], path: &str) -> &'a VolumeEntry {
    entries
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| panic!("no {path}"))
}

/// Unlocks the locked folder `name` of the volume with `password`.
pub(super) fn unlock(
    fs: &dyn VolumeFs,
    volume: &[u8],
    entries: &[VolumeEntry],
    name: &str,
    password: &[u8],
) -> Result<Arc<dyn VolumeFs>, UnlockError> {
    let folder = find(entries, name);
    assert!(folder.locked, "{name} is not locked");
    let lock = fs.folder_lock(&mut Cursor::new(volume), folder.file)?;
    let key = lock.unlock(password, &CancelToken::default())?;
    Ok(fs.open_folder(&mut Cursor::new(volume), folder.file, &key)?)
}

#[test]
fn folders_with_a_passphrase_protector_are_listed_locked() {
    let volume = volume();
    let fs = ExtDriver
        .open(&mut Cursor::new(&volume), volume.len() as u64)
        .unwrap();
    let entries = scan_all(&*fs, &volume).unwrap();
    for (name, _) in LOCKED {
        let folder = find(&entries, name);
        assert!(folder.locked && folder.is_dir(), "{name}");
        // Their contents are not listed.
        assert!(
            !entries
                .iter()
                .any(|entry| entry.path.starts_with(&format!("{name}/")))
        );
    }
    assert!(!find(&entries, "nokey").locked);
    assert!(!find(&entries, "adiantum").locked);
    let plain = find(&entries, "plain.txt");
    assert_eq!(read(&*fs, &volume, plain).unwrap(), b"not encrypted\n");
}

#[test]
fn unlocked_folders_list_and_read_like_the_source_tree() {
    let volume = volume();
    let fs = ExtDriver
        .open(&mut Cursor::new(&volume), volume.len() as u64)
        .unwrap();
    let entries = scan_all(&*fs, &volume).unwrap();
    for (name, password) in LOCKED {
        let folder = unlock(&*fs, &volume, &entries, name, password).unwrap();
        let inside = scan_all(&*folder, &volume).unwrap();
        let mut paths: Vec<&str> = inside.iter().map(|entry| entry.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                LONG,
                "big.bin",
                "exactly-16-bytes",
                "link",
                "nested",
                "nested/deep.txt",
                "readme.txt"
            ],
            "{name}"
        );
        for (path, data) in [
            ("readme.txt", format!("secret {name}\n").into_bytes()),
            (LONG, b"long\n".to_vec()),
            ("exactly-16-bytes", b"sixteen\n".to_vec()),
            ("nested/deep.txt", b"deep\n".to_vec()),
            ("big.bin", big()),
        ] {
            assert_eq!(
                read(&*folder, &volume, find(&inside, path)).unwrap(),
                data,
                "{name}/{path}"
            );
        }
        assert_eq!(
            find(&inside, "link").kind,
            VolumeEntryKind::Symlink("readme.txt".into()),
            "{name}"
        );
        // Times and modes come from the inodes as for plain files.
        assert_eq!(find(&inside, "readme.txt").mode, Some(0o100_644));
    }
}

#[test]
fn a_wrong_passphrase_is_wrong_and_another_protector_does_not_open_it() {
    let volume = volume();
    let fs = ExtDriver
        .open(&mut Cursor::new(&volume), volume.len() as u64)
        .unwrap();
    let entries = scan_all(&*fs, &volume).unwrap();
    for (name, password) in [("v2", &b"wrong"[..]), ("v2", LOGIN), ("lblk64", CUSTOM)] {
        assert!(
            matches!(
                unlock(&*fs, &volume, &entries, name, password),
                Err(UnlockError::WrongPassword)
            ),
            "{name}"
        );
    }
}

#[test]
fn files_without_a_key_fail_with_the_reason() {
    let volume = volume();
    let fs = ExtDriver
        .open(&mut Cursor::new(&volume), volume.len() as u64)
        .unwrap();
    let entries = scan_all(&*fs, &volume).unwrap();
    // No metadata: no-key names (base64url of the 8-byte folder hash and
    // the ciphertext), and files that cannot be read.
    let nokey: Vec<&VolumeEntry> = entries
        .iter()
        .filter(|entry| entry.path.starts_with("nokey/"))
        .collect();
    assert_eq!(nokey.len(), 5);
    for entry in &nokey {
        let name = entry
            .path
            .trim_start_matches("nokey/")
            .split('/')
            .next_back()
            .unwrap();
        assert!(
            URL_SAFE_NO_PAD
                .decode(name)
                .is_ok_and(|raw| raw.len() >= 8 + fscrypt::MIN_NAME),
            "{name}"
        );
        assert!(
            name.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
            "{name}"
        );
    }
    let file = nokey
        .iter()
        .find(|entry| entry.kind == VolumeEntryKind::File && entry.size == 13)
        .expect("readme.txt");
    let error = read(&*fs, &volume, file).unwrap_err().to_string();
    assert!(
        error.contains("encrypted folder whose key is not available"),
        "{error}"
    );
    assert!(error.contains("no fscrypt metadata"), "{error}");
    // Adiantum: refused naming the mode.
    let file = entries
        .iter()
        .find(|entry| entry.path.starts_with("adiantum/") && entry.kind == VolumeEntryKind::File)
        .unwrap();
    let error = read(&*fs, &volume, file).unwrap_err().to_string();
    assert!(error.contains("Adiantum"), "{error}");
    // A link without its key: the no-key form of its target (no folder
    // hash: zeros, as the kernel).
    let link = entries
        .iter()
        .find(|entry| {
            entry.path.starts_with("nokey/") && matches!(entry.kind, VolumeEntryKind::Symlink(_))
        })
        .unwrap();
    let VolumeEntryKind::Symlink(target) = &link.kind else {
        unreachable!()
    };
    assert!(target.starts_with("AAAAAAAAAA"), "{target}");
}

/// A decrypted name is whatever the key makes of the stored bytes: one that
/// is `.`, `..` or holds `/` or NUL is refused, never used as a path.
#[test]
fn decrypted_names_that_cannot_be_names_are_refused() {
    for name in [&b""[..], b".", b"..", b"a/b", b"/", b"a\0b"] {
        assert!(!valid_name(name), "{name:?}");
    }
    for name in [&b"..."[..], b".hidden", b"a..b", b"\xff\xfe"] {
        assert!(valid_name(name), "{name:?}");
    }
}

/// The folders `fscrypt_kernel_make.sh` encrypted with the `fscrypt` tool and
/// Linux 7.3 listed locked: every no-key name (and link target) as the
/// kernel shows it. Folders of one block and htree folders carry their
/// folder hash (half MD4, TEA or the legacy hash, signed or unsigned, with
/// the volume's seed), linear folders of a volume without `dir_index` zeros,
/// casefolded ones the hash stored in each entry; names over 149 bytes end
/// in a SHA-256.
#[test]
fn no_key_names_equal_the_kernels() {
    for variant in [
        "md4-signed",
        "md4-unsigned",
        "tea-unsigned",
        "legacy-signed",
        "linear",
        "casefold",
    ] {
        let volume = fixtures::vdisk(&format!("fscrypt-kernel-{variant}.img"));
        let listed = fixtures::vdisk(&format!("fscrypt-kernel-{variant}.names"));
        let listed = String::from_utf8(listed).unwrap();
        let fs = ExtDriver
            .open(&mut Cursor::new(&volume), volume.len() as u64)
            .unwrap();
        let entries = scan_all(&*fs, &volume).unwrap();
        assert!(!find(&entries, "enc").locked, "{variant}");
        let mut found: Vec<String> = entries
            .iter()
            .filter(|entry| entry.path.starts_with("enc/"))
            .map(|entry| {
                let (kind, target) = match &entry.kind {
                    VolumeEntryKind::Dir => ("d", ""),
                    VolumeEntryKind::File => ("f", ""),
                    VolumeEntryKind::Symlink(target) => ("l", target.as_str()),
                    VolumeEntryKind::Special(_) => ("?", ""),
                };
                format!("{}\t{kind}\t{target}", entry.path)
            })
            .collect();
        found.sort_unstable();
        let listed: Vec<&str> = listed.lines().collect();
        assert_eq!(found, listed, "{variant}");
    }
}

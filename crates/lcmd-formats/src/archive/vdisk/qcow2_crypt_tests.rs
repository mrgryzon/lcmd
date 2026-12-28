//! Encrypted QCOW2 images: the fixtures made by qemu-img (LUKS and legacy
//! AES, password `secret`), synthetic legacy AES images (the key and the IVs
//! exactly as QEMU makes them) and hostile headers.
use std::io::{Cursor, Read};

use aes::Aes128;
use aes::cipher::consts::U16;
use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use proptest::prelude::*;

#[path = "../../../tests/support/qcow2_builder.rs"]
#[allow(dead_code)]
mod builder;

use super::super::tests::mbr_disk;
use super::super::{Backing, DiskImage, FileAccess, open_disk, test_fixtures};
use super::*;

const LUKS: &str = "qcow2-luks-gpt.qcow2";
const AES: &str = "qcow2-aes-gpt.qcow2";

fn open(bytes: &[u8]) -> Result<Disk, DiskError> {
    open_disk(&mut Cursor::new(bytes), bytes.len() as u64, QCOW2)
}

fn unlock(bytes: &[u8], password: &str) -> Result<Disk, UnlockError> {
    let disk = open(bytes)?;
    let lock = disk.lock().expect("an encrypted image").clone();
    let decryption = lock.unlock(
        &disk,
        &mut Cursor::new(bytes),
        password.as_bytes(),
        &CancelToken::default(),
    )?;
    Ok(disk.unlocked(decryption))
}

fn read_disk(disk: &Disk, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    disk.reader(Cursor::new(bytes))
        .read_to_end(&mut out)
        .unwrap();
    out
}

#[test]
fn fixtures_are_locked_until_unlocked() {
    for (name, lock_name, numbers) in [
        (LUKS, "LUKS1", IvNumbers::Image),
        (AES, "AES", IvNumbers::Logical),
    ] {
        let bytes = test_fixtures::vdisk(name);
        let disk = open(&bytes).unwrap();
        let lock = disk.lock().unwrap();
        assert_eq!(lock.name(), lock_name);
        assert_eq!(lock.iv_numbers(), numbers);
        assert_eq!(disk.size, 2 << 20);
        // Never writable, locked or not.
        assert!(matches!(
            disk.write_support(),
            WriteSupport::ReadOnly(crypt::IMAGE_WRITE_MESSAGE)
        ));
        // Nothing is read before the image is unlocked.
        let mut sector = [0; 512];
        assert!(
            disk.reader(Cursor::new(&bytes))
                .read_exact(&mut sector)
                .is_err()
        );
        let Err(error) = DiskImage::open(Cursor::new(&bytes), bytes.len() as u64, QCOW2) else {
            panic!("{name}: opened without a password");
        };
        assert_eq!(error.to_string(), crypt::LOCKED_IMAGE_MESSAGE);
        let DiskError::Refused(refusal) = error else {
            panic!("{name}: not refused");
        };
        assert_eq!(refusal.category, Category::Encrypted);
        assert_eq!(refusal.items[0].value.as_deref(), Some(lock_name));
        assert!(refusal.facts.iter().any(|fact| fact.label == "Encryption"));

        let unlocked = unlock(&bytes, "secret").unwrap();
        assert!(unlocked.lock().is_none());
        // LUKS is written once unlocked; the legacy AES never.
        match (numbers, unlocked.write_support()) {
            (IvNumbers::Image, WriteSupport::Writable(_))
            | (IvNumbers::Logical, WriteSupport::ReadOnly(AES_WRITE_MESSAGE)) => {}
            (_, other) => panic!("{name}: {other:?}"),
        }
        let (image, _) = DiskImage::from_disk(
            Cursor::new(&bytes),
            QCOW2,
            unlocked.clone(),
            super::super::FILE_SYSTEMS,
        )
        .unwrap();
        assert_eq!(image.scheme, Some(super::super::Scheme::Gpt), "{name}");
        let plain = read_disk(&unlocked, &bytes);
        assert_eq!(&plain[512..520], b"EFI PART", "{name}");
        for wrong in ["", "wrong", "secret ", "Secret"] {
            assert!(
                matches!(unlock(&bytes, wrong), Err(UnlockError::WrongPassword)),
                "{name}: {wrong:?}"
            );
        }
    }
    // Both hold the same disk.
    let luks = test_fixtures::vdisk(LUKS);
    let aes = test_fixtures::vdisk(AES);
    assert!(
        read_disk(&unlock(&luks, "secret").unwrap(), &luks)
            == read_disk(&unlock(&aes, "secret").unwrap(), &aes)
    );
}

#[test]
fn luks_facts_name_the_cipher_and_keys_stay_hidden() {
    let bytes = test_fixtures::vdisk(LUKS);
    let disk = open(&bytes).unwrap();
    let facts = disk.lock().unwrap().facts();
    let fact = |label: &str| {
        facts
            .iter()
            .find(|fact| fact.label == label)
            .map(|fact| fact.value.as_str())
    };
    assert_eq!(fact("Encryption"), Some("LUKS (crypt_method 2)"));
    assert_eq!(fact("LUKS version"), Some("1"));
    assert_eq!(fact("Cipher"), Some("aes"));
    assert_eq!(fact("Cipher mode"), Some("xts-plain64"));
    assert_eq!(fact("Hash"), Some("sha256"));
    // Debug output of the locked and the unlocked disk holds no key: only
    // names and layouts (the AES key is the password itself).
    for (name, password) in [(LUKS, "secret"), (AES, "secret")] {
        let bytes = test_fixtures::vdisk(name);
        let unlocked = unlock(&bytes, password).unwrap();
        for text in [
            format!("{:?}", open(&bytes).unwrap()),
            format!("{unlocked:?}"),
        ] {
            assert!(!text.contains("secret"), "{text}");
            assert!(!text.contains("736563726574"), "{text}");
            assert!(!text.contains("115, 101, 99"), "{text}");
        }
    }
}

/// Encrypts `data` (one 512-byte sector) in place with AES-128-CBC under
/// `key` and the `plain64` IV of `sector`.
fn encrypt_sector(key: &[u8; 16], sector: u64, data: &mut [u8]) {
    let aes = Aes128::new(&(*key).into());
    let mut previous = Array::<u8, U16>::default();
    previous[..8].copy_from_slice(&sector.to_le_bytes());
    for block in data.as_chunks_mut::<16>().0 {
        let mut next = Array::<u8, U16>::default();
        for (out, (plain, chain)) in next.iter_mut().zip(block.iter().zip(previous.iter())) {
            *out = plain ^ chain;
        }
        aes.encrypt_block(&mut next);
        block.copy_from_slice(&next);
        previous = next;
    }
}

/// The image itself as the only image file.
struct One<'a>(Cursor<&'a [u8]>);

impl FileAccess for One<'_> {
    fn file(&mut self, _: u32) -> std::io::Result<&mut dyn ReadSeek> {
        Ok(&mut self.0)
    }
}

/// A legacy AES image of `plain` (a disk) with `key`: built unencrypted,
/// then every data cluster encrypted in place with IVs of the logical
/// sector, as QEMU's qcow encryption does.
fn aes_image(plain: &[u8], key: &[u8; 16], cluster_bits: u32) -> Vec<u8> {
    let built = builder::Qcow2 {
        cluster_bits,
        ..builder::Qcow2::default()
    }
    .build(plain);
    let mut bytes = built.bytes.clone();
    let disk = open(&bytes).unwrap();
    let mut offset = 0;
    while offset < disk.size {
        let extent = disk
            .map()
            .extent(offset, &mut One(Cursor::new(built.bytes.as_slice())))
            .unwrap();
        if let Backing::Image { offset: at, .. } = extent.backing {
            let at = usize::try_from(at).unwrap();
            let len = usize::try_from(extent.len).unwrap();
            for (index, sector) in bytes[at..at + len]
                .as_chunks_mut::<512>()
                .0
                .iter_mut()
                .enumerate()
            {
                encrypt_sector(key, offset / 512 + index as u64, sector);
            }
        }
        offset += extent.len;
    }
    bytes[32..36].copy_from_slice(&CRYPT_AES.to_be_bytes());
    bytes
}

#[test]
fn legacy_aes_uses_the_first_16_password_bytes_and_logical_ivs() {
    let disk = mbr_disk();
    let key = *b"0123456789abcdef";
    for cluster_bits in [9, 12, 16] {
        let bytes = aes_image(&disk.bytes, &key, cluster_bits);
        // Longer passwords are cut to 16 bytes, as QEMU does.
        for password in ["0123456789abcdef", "0123456789abcdef and more"] {
            let unlocked = unlock(&bytes, password).unwrap();
            assert!(read_disk(&unlocked, &bytes) == disk.bytes, "{cluster_bits}");
        }
        assert!(matches!(
            unlock(&bytes, "0123456789abcde"),
            Err(UnlockError::WrongPassword)
        ));
    }
    // A short password is padded with zeros.
    let mut short = [0; 16];
    short[..3].copy_from_slice(b"abc");
    let bytes = aes_image(&disk.bytes, &short, 16);
    assert!(read_disk(&unlock(&bytes, "abc").unwrap(), &bytes) == disk.bytes);
}

#[test]
fn cancelling_stops_unlocking() {
    for name in [LUKS, AES] {
        let bytes = test_fixtures::vdisk(name);
        let disk = open(&bytes).unwrap();
        let cancel = CancelToken::default();
        cancel.cancel();
        let result =
            disk.lock()
                .unwrap()
                .unlock(&disk, &mut Cursor::new(&bytes), b"secret", &cancel);
        assert!(
            matches!(result, Err(UnlockError::Disk(DiskError::Cancelled))),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn image_offsets_count_the_luks_ivs() {
    // Read with logical IV numbers, the LUKS image decrypts to garbage: QEMU
    // counts them from the start of the image file.
    let bytes = test_fixtures::vdisk(LUKS);
    let unlocked = unlock(&bytes, "secret").unwrap();
    let plain = read_disk(&unlocked, &bytes);
    let disk = open(&bytes).unwrap();
    let decryption = disk.lock().unwrap().unlock(
        &disk,
        &mut Cursor::new(&bytes),
        b"secret",
        &CancelToken::default(),
    );
    let logical = Disk::new(disk.size, disk.map().clone()).with_decryption(decryption.unwrap());
    assert!(read_disk(&logical, &bytes)[512..520] != plain[512..520]);
}

/// Opens, unlocks and reads `bytes`: errors are fine, panics are not.
fn try_everything(bytes: &[u8], password: &str) {
    let Ok(disk) = open(bytes) else {
        return;
    };
    let disk = match disk.lock().cloned() {
        Some(lock) => {
            match lock.unlock(
                &disk,
                &mut Cursor::new(bytes),
                password.as_bytes(),
                &CancelToken::default(),
            ) {
                Ok(decryption) => disk.unlocked(decryption),
                Err(_) => return,
            }
        }
        None => disk,
    };
    if let Ok((image, mut reader)) =
        DiskImage::from_disk(Cursor::new(bytes), QCOW2, disk, super::super::FILE_SYSTEMS)
    {
        for volume in &image.volumes {
            let _ = volume.open_fs(&mut reader);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn damaged_encrypted_images_never_panic(
        luks in any::<bool>(),
        flips in proptest::collection::vec((0..24_576_usize, any::<u8>()), 1..8),
        cut in proptest::option::of(0..200_000_usize),
    ) {
        let mut bytes = test_fixtures::vdisk(if luks { LUKS } else { AES });
        for (at, value) in flips {
            if at < bytes.len() {
                bytes[at] ^= value | 1;
            }
        }
        if let Some(cut) = cut {
            bytes.truncate(cut);
        }
        try_everything(&bytes, "secret");
    }

    #[test]
    fn random_crypto_header_extensions_never_panic(
        fields in proptest::collection::vec(any::<u8>(), 24..64),
    ) {
        let mut bytes = test_fixtures::vdisk(LUKS);
        // The extensions start at byte 112 of the header.
        bytes[112..112 + fields.len()].copy_from_slice(&fields);
        try_everything(&bytes, "secret");
    }
}

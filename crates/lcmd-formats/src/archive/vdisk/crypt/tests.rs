#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;

use aes::Aes128;
use aes::cipher::KeyInit;
use proptest::prelude::*;
use xts_mode::{Xts128, get_tweak_default};

use super::*;
use crate::archive::vdisk::device::{Backing, BlockMap, Disk, Extent, FileAccess};

const KEY: [u8; 32] = [7; 32];

/// `plain` encrypted with AES-128-XTS-plain64 under [`KEY`] in sectors of
/// `sector` bytes, IV numbers per `iv_unit` bytes from `first`.
fn encrypt(plain: &[u8], sector: usize, iv_unit: u64, first: u64) -> Vec<u8> {
    let xts = Xts128::new(
        Aes128::new_from_slice(&KEY[..16]).unwrap(),
        Aes128::new_from_slice(&KEY[16..]).unwrap(),
    );
    let mut out = plain.to_vec();
    for (index, chunk) in (0_u64..).zip(out.chunks_mut(sector)) {
        let number = first + index * sector as u64 / iv_unit;
        xts.encrypt_sector(chunk, get_tweak_default(u128::from(number)));
    }
    out
}

fn decryption(sector: u32, iv_unit: u32, iv_offset: u64) -> Decryption {
    Decryption {
        cipher: CipherSpec::parse("aes-xts-plain64")
            .unwrap()
            .cipher(&KEY)
            .unwrap(),
        sector_size: sector,
        iv_unit,
        iv_offset,
    }
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| (index * 7 + index / 251) as u8)
        .collect()
}

#[test]
fn layouts_are_checked() {
    assert!(decryption(512, 512, 0).is_valid());
    assert!(decryption(4096, 4096, 0).is_valid());
    assert!(decryption(4096, 512, 0).is_valid());
    assert!(!decryption(256, 256, 0).is_valid());
    assert!(!decryption(8192, 8192, 0).is_valid());
    assert!(!decryption(4096, 1024, 0).is_valid());
}

/// AES-XTS with two AES-192 keys (`--key-size 384`) matches the reference.
#[test]
fn aes_192_xts_matches_the_reference() {
    let key: Vec<u8> = (0..48).collect();
    let xts = Xts128::new(
        aes::Aes192::new_from_slice(&key[..24]).unwrap(),
        aes::Aes192::new_from_slice(&key[24..]).unwrap(),
    );
    let plain = pattern(1024);
    let mut expected = plain.clone();
    for (number, chunk) in (5_u64..).zip(expected.chunks_mut(512)) {
        xts.encrypt_sector(chunk, get_tweak_default(u128::from(number)));
    }
    let cipher = CipherSpec::parse("aes-xts-plain64")
        .unwrap()
        .cipher(&key)
        .unwrap();
    let mut ours = plain.clone();
    for (number, chunk) in (5_u64..).zip(ours.chunks_mut(512)) {
        assert!(cipher.encrypt(number, chunk));
    }
    assert_eq!(ours, expected);
    for (number, chunk) in (5_u64..).zip(ours.chunks_mut(512)) {
        cipher.decrypt(number, chunk);
    }
    assert_eq!(ours, plain);
}

#[test]
fn ciphers_are_parsed() {
    assert!(CipherSpec::parse("aes-xts-plain64").is_ok());
    assert!(CipherSpec::parse("AES-CBC-ESSIV:SHA256").is_ok());
    assert!(CipherSpec::parse_luks1("aes", "cbc-plain").is_ok());
    for refused in [
        "aes-ecb",
        "aes-xts-benbi",
        "serpent-xts-plain64",
        "capi:xts(aes)-plain64",
        "",
    ] {
        assert!(CipherSpec::parse(refused).is_err(), "{refused}");
    }
    let xts = CipherSpec::parse("aes-xts-plain64").unwrap();
    assert!(xts.cipher(&[0; 16]).is_err());
    assert!(xts.cipher(&[0; 40]).is_err());
    assert!(xts.cipher(&[0; 64]).is_ok());
    let cbc = CipherSpec::parse("aes-cbc-plain64").unwrap();
    assert!(cbc.cipher(&[0; 24]).is_ok());
    assert!(cbc.cipher(&[0; 64]).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Unaligned reads and seeks give the plain bytes, for every layout.
    #[test]
    fn decrypting_readers_read_like_the_plain_volume(
        layout in 0..3_usize,
        reads in proptest::collection::vec((0..20_000_u64, 1..9000_usize), 1..12),
    ) {
        let (sector, iv_unit, offset) = [(512, 512, 0), (4096, 4096, 5), (4096, 512, 0)][layout];
        let plain = pattern(16 * 4096);
        let mut image = vec![0xEE; 3 * 512];
        image.extend(encrypt(&plain, sector as usize, u64::from(iv_unit), offset));
        image.extend([0xDD; 700]);
        let region = Region { offset: 3 * 512, len: plain.len() as u64 + 100 };
        let mut reader = DecryptingReader::new(Cursor::new(&image), region, decryption(sector, iv_unit, offset));
        prop_assert_eq!(reader.len(), plain.len() as u64);
        for (at, len) in reads {
            reader.seek(SeekFrom::Start(at)).unwrap();
            let mut buffer = vec![0; len];
            let mut filled = 0;
            while filled < len {
                let count = reader.read(&mut buffer[filled..]).unwrap();
                if count == 0 {
                    break;
                }
                filled += count;
            }
            let start = (at as usize).min(plain.len());
            let end = (start + len).min(plain.len());
            prop_assert_eq!(&buffer[..filled], &plain[start..end]);
        }
    }
}

/// A disk of 64 KiB: block 1 (16 KiB at 16 KiB) unallocated, the rest at
/// image offset `logical + 1024`.
#[derive(Debug)]
struct Holes;

impl BlockMap for Holes {
    fn extent(&self, offset: u64, _: &mut dyn FileAccess) -> io::Result<Extent> {
        let block = offset / 16384;
        let len = 16384 - offset % 16384;
        Ok(Extent {
            len,
            backing: if block == 1 {
                Backing::Zero
            } else {
                Backing::Image {
                    file: 0,
                    offset: offset + 1024,
                }
            },
        })
    }
}

#[test]
fn encrypted_disks_decrypt_image_data_and_keep_holes_zero() {
    let plain = pattern(65536);
    let mut image = vec![0; 1024];
    image.extend(encrypt(&plain, 512, 512, 0));
    let disk = Disk::new(65536, Arc::new(Holes)).with_decryption(decryption(512, 512, 0));
    let mut reader = disk.reader(Cursor::new(&image));
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(&out[..16384], &plain[..16384]);
    assert!(out[16384..32768].iter().all(|byte| *byte == 0));
    assert_eq!(&out[32768..], &plain[32768..]);
    // Unaligned.
    reader.seek(SeekFrom::Start(40_001)).unwrap();
    let mut some = [0; 1000];
    reader.read_exact(&mut some).unwrap();
    assert_eq!(&some[..], &plain[40_001..41_001]);
    // Debug output names the layout, not the key.
    let debug = format!("{disk:?}");
    assert!(debug.contains("sector_size: 512"), "{debug}");
}

#[test]
fn the_key_cache_is_bounded_and_can_be_cleared() {
    let cache = KeyCache::default();
    for id in 0..=MAX_KEYS {
        cache.insert([id as u8; 32], decryption(512, 512, 0));
    }
    assert!(cache.get(&[0; 32]).is_none());
    assert!(cache.get(&[MAX_KEYS as u8; 32]).is_some());
    cache.clear();
    assert!(cache.get(&[MAX_KEYS as u8; 32]).is_none());
    assert!(format!("{cache:?}").contains("keys: 0"));
}

/// Every cipher mode, IV and key size a [`CipherSpec`] accepts.
fn every_cipher() -> Vec<(String, usize)> {
    let mut all = Vec::new();
    for iv in ["plain", "plain64", "essiv:sha256"] {
        for (mode, keys) in [("xts", &[32, 64][..]), ("cbc", &[16, 24, 32][..])] {
            for key in keys {
                all.push((format!("aes-{mode}-{iv}"), *key));
            }
        }
    }
    all
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// `decrypt(encrypt(x)) == x` for every mode, IV and key size, any
    /// sector number and any whole number of AES blocks; the ciphertext
    /// differs from the plain text and depends on the sector number.
    #[test]
    fn every_cipher_mode_decrypts_what_it_encrypts(
        key in proptest::collection::vec(any::<u8>(), 64),
        sector in any::<u64>(),
        blocks in 1..256_usize,
        seed in any::<u8>(),
    ) {
        let plain: Vec<u8> = (0..blocks * 16)
            .map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed))
            .collect();
        for (name, key_bytes) in every_cipher() {
            let cipher = CipherSpec::parse(&name).unwrap().cipher(&key[..key_bytes]).unwrap();
            prop_assert!(cipher.can_encrypt());
            let mut data = plain.clone();
            prop_assert!(cipher.encrypt(sector, &mut data));
            prop_assert!(data != plain, "{} {}", name, key_bytes);
            let mut other = plain.clone();
            prop_assert!(cipher.encrypt(sector ^ 1, &mut other));
            prop_assert!(other != data, "{} {}: same IV", name, key_bytes);
            cipher.decrypt(sector, &mut data);
            prop_assert!(data == plain, "{} {}", name, key_bytes);
        }
    }

    /// [`Decryption::encrypt_at`] is the inverse of
    /// [`Decryption::decrypt_at`] for every sector layout, and encrypts as
    /// the XTS crate does with the IV numbers dm-crypt counts.
    #[test]
    fn decryption_layouts_encrypt_what_they_decrypt(
        layout in prop_oneof![Just((512_u32, 512_u32)), Just((4096, 4096)), Just((4096, 512))],
        first in 0..64_u64,
        sectors in 1..6_usize,
        iv_offset in 0..1000_u64,
    ) {
        let (sector, iv_unit) = layout;
        let decryption = decryption(sector, iv_unit, iv_offset);
        let offset = first * u64::from(sector);
        let plain = pattern(sectors * sector as usize);
        let mut data = plain.clone();
        decryption.encrypt_at(offset, &mut data).unwrap();
        let number = iv_offset + offset / u64::from(iv_unit);
        prop_assert!(data == encrypt(&plain, sector as usize, u64::from(iv_unit), number));
        decryption.decrypt_at(offset, &mut data);
        prop_assert!(data == plain);
    }
}

/// A cipher that only decrypts.
#[derive(Debug)]
struct ReadOnly;

impl SectorCipher for ReadOnly {
    fn decrypt(&self, _: u64, _: &mut [u8]) {}
}

#[test]
fn encryption_needs_whole_sectors_and_a_cipher_that_encrypts() {
    let xts = decryption(512, 512, 0);
    assert!(xts.can_encrypt());
    let mut data = vec![1; 1024];
    // Not at a sector, not whole sectors: refused, nothing encrypted.
    assert!(xts.encrypt_at(100, &mut data).is_err());
    assert!(xts.encrypt_at(0, &mut data[..700]).is_err());
    assert!(data.iter().all(|byte| *byte == 1));
    // Not whole AES blocks: the cipher refuses.
    assert!(!xts.cipher.encrypt(0, &mut [0; 15]));
    assert!(!xts.cipher.encrypt(0, &mut []));
    // A cipher that only decrypts (BitLocker) is never used to write.
    let read_only = Decryption {
        cipher: Arc::new(ReadOnly),
        ..decryption(512, 512, 0)
    };
    assert!(!read_only.can_encrypt());
    let error = read_only.encrypt_at(0, &mut data).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    // An invalid layout never encrypts either.
    assert!(!decryption(256, 256, 0).can_encrypt());
}

#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read};

use proptest::prelude::*;

use super::super::kdf::{Hash, KDF_TOO_COSTLY, pbkdf2};
use super::super::{DecryptingReader, UnlockError};
use super::*;
use crate::archive::vdisk::test_fixtures;
use crate::archive::vdisk::{FileSystem, ScanLimits, VolumeEntryKind, identify};

/// The bare LUKS fixtures (password `secret`): name, version (LUKS1 first).
const FIXTURES: [(&str, &str); 4] = [
    ("luks1.img", "LUKS1"),
    ("luks2-pbkdf2.img", "LUKS2"),
    ("luks2-argon2id.img", "LUKS2"),
    ("luks2-reencrypted.img", "LUKS2"),
];

fn fixture(name: &str) -> Vec<u8> {
    test_fixtures::vdisk(name)
}

fn open(bytes: &[u8]) -> Result<LuksVolume, DiskError> {
    open_with(
        &mut Cursor::new(bytes),
        bytes.len() as u64,
        KdfLimits::default(),
    )
}

fn unlock(bytes: &[u8], password: &str) -> Result<Decryption, UnlockError> {
    let header = open(bytes)?;
    header.unlock(
        &mut Cursor::new(bytes),
        password.as_bytes(),
        &CancelToken::default(),
    )
}

/// The decrypted payload of `bytes`.
fn decrypted(bytes: &[u8], decryption: Decryption) -> Vec<u8> {
    let header = open(bytes).unwrap();
    let mut reader = DecryptingReader::new(Cursor::new(bytes), header.payload(), decryption);
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    out
}

/// The files of the FAT volume `volume`, with their contents.
fn files(volume: &[u8]) -> Vec<(String, Vec<u8>)> {
    let region = Region::whole(volume.len() as u64);
    let file_system = identify(&mut Cursor::new(volume), region).unwrap();
    let FileSystem::Readable { driver, .. } = file_system else {
        panic!("not readable: {file_system:?}");
    };
    let mut cursor = Cursor::new(volume);
    let fs = driver.open(&mut cursor, region.len).unwrap();
    let mut entries = Vec::new();
    fs.scan(
        &mut cursor,
        ScanLimits {
            max_entries: 100,
            max_depth: 8,
        },
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )
    .unwrap();
    let mut out = Vec::new();
    for entry in entries {
        if entry.kind != VolumeEntryKind::File {
            continue;
        }
        let mut data = Vec::new();
        fs.open_file(
            Box::new(Cursor::new(volume.to_vec())),
            entry.file,
            entry.size,
        )
        .unwrap()
        .take(entry.size)
        .read_to_end(&mut data)
        .unwrap();
        out.push((entry.path, data));
    }
    out.sort();
    out
}

#[test]
fn cryptsetup_volumes_unlock_and_hold_their_fat_volume() {
    for (name, version) in FIXTURES {
        let bytes = fixture(name);
        let mut probe_reader = Cursor::new(&bytes);
        let mut probe = VolumeProbe::new(&bytes[..4096], bytes.len() as u64, &mut probe_reader);
        assert_eq!(Luks.identify(&mut probe).unwrap(), Some(version), "{name}");
        assert!(
            Luks.bare_volume(&bytes[..1024], bytes.len() as u64),
            "{name}"
        );
        let decryption = unlock(&bytes, "secret").unwrap_or_else(|error| panic!("{name}: {error}"));
        let volume = decrypted(&bytes, decryption);
        assert_eq!(&volume[510..512], &[0x55, 0xAA], "{name}");
        assert_eq!(
            files(&volume),
            vec![
                ("Docs/notes.txt".to_owned(), b"an encrypted note\n".to_vec()),
                ("README.TXT".to_owned(), b"hello from LUKS\n".to_vec()),
            ],
            "{name}"
        );
    }
}

#[test]
fn any_keyslot_opens_and_wrong_passwords_are_wrong() {
    let bytes = fixture("luks1.img");
    let decryption = unlock(&bytes, "other").unwrap();
    assert_eq!(&decrypted(&bytes, decryption)[510..512], &[0x55, 0xAA]);
    for (name, _) in FIXTURES {
        let bytes = fixture(name);
        assert!(
            matches!(unlock(&bytes, "Secret"), Err(UnlockError::WrongPassword)),
            "{name}"
        );
        assert!(matches!(
            unlock(&bytes, ""),
            Err(UnlockError::WrongPassword)
        ));
    }
}

#[test]
fn unlocking_can_be_cancelled() {
    let bytes = fixture("luks2-pbkdf2.img");
    let header = open(&bytes).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let error = header
        .unlock(&mut Cursor::new(&bytes), b"secret", &cancel)
        .unwrap_err();
    assert!(
        matches!(error, UnlockError::Disk(DiskError::Cancelled)),
        "{error}"
    );
}

#[test]
fn key_material_is_not_in_debug_output() {
    for (name, _) in FIXTURES {
        let bytes = fixture(name);
        let header = open(&bytes).unwrap();
        let debug = format!("{header:?}");
        assert!(!debug.contains("salt"), "{debug}");
        // The stored master key digest (LUKS1: bytes 112..132).
        if name == "luks1.img" {
            assert!(
                !debug.contains(&format!("{:?}", &bytes[112..116])[1..12]),
                "{debug}"
            );
        }
        let decryption = unlock(&bytes, "secret").unwrap();
        let debug = format!("{decryption:?}");
        assert!(debug.contains("AesSectors"), "{debug}");
        assert!(!debug.contains("engine"), "{debug}");
    }
    let key = [0x42_u8; 32];
    let cipher = CipherSpec::parse("aes-xts-plain64")
        .unwrap()
        .cipher(&key)
        .unwrap();
    let debug = format!("{cipher:?}");
    assert!(!debug.contains("66"), "{debug}");
}

#[test]
fn pbkdf2_matches_the_reference() {
    // RFC 6070.
    let mut out = [0; 20];
    pbkdf2(
        Hash::Sha1,
        b"password",
        b"salt",
        4096,
        &mut out,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        out,
        [
            0x4b, 0x00, 0x79, 0x01, 0xb7, 0x65, 0x48, 0x9a, 0xbe, 0xad, 0x49, 0xd9, 0x26, 0xf7,
            0x21, 0xd0, 0x65, 0xa4, 0x29, 0xc1
        ]
    );
    for hash in [Hash::Sha1, Hash::Sha256, Hash::Sha512] {
        for len in [16, 20, 32, 64, 100] {
            let mut ours = vec![0; len];
            pbkdf2(
                hash,
                b"pass",
                b"NaCl salt",
                5000,
                &mut ours,
                &CancelToken::default(),
            )
            .unwrap();
            let mut theirs = vec![0; len];
            match hash {
                Hash::Sha1 => {
                    ::pbkdf2::pbkdf2_hmac::<sha1::Sha1>(b"pass", b"NaCl salt", 5000, &mut theirs);
                }
                Hash::Sha256 => {
                    ::pbkdf2::pbkdf2_hmac::<sha2::Sha256>(b"pass", b"NaCl salt", 5000, &mut theirs);
                }
                Hash::Sha512 => {
                    ::pbkdf2::pbkdf2_hmac::<sha2::Sha512>(b"pass", b"NaCl salt", 5000, &mut theirs);
                }
            }
            assert_eq!(ours, theirs, "{hash:?} {len}");
        }
    }
}

/// Rewrites the JSON of both LUKS2 header copies of `bytes` with `edit` and
/// fixes their checksums.
fn edit_luks2_json(bytes: &mut [u8], edit: impl Fn(&str) -> String) {
    let size = u64::from_be_bytes(bytes[8..16].try_into().unwrap()) as usize;
    for copy in [0, size] {
        let json = &bytes[copy + 4096..copy + size];
        let end = json.iter().position(|byte| *byte == 0).unwrap();
        let text = edit(std::str::from_utf8(&json[..end]).unwrap());
        assert!(text.len() < size - 4096);
        let area = &mut bytes[copy + 4096..copy + size];
        area.fill(0);
        area[..text.len()].copy_from_slice(text.as_bytes());
        fix_luks2_checksum(&mut bytes[copy..copy + size]);
    }
}

fn fix_luks2_checksum(header: &mut [u8]) {
    header[448..512].fill(0);
    let checksum = Sha256::digest(&*header);
    header[448..480].copy_from_slice(&checksum);
}

#[test]
fn costly_key_derivations_are_refused() {
    let reason = |result: Result<LuksVolume, DiskError>| match result {
        Err(DiskError::Refused(refusal)) => {
            assert_eq!(refusal.category, crate::archive::vdisk::Category::Encrypted);
            refusal.message
        }
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("opened"),
    };
    // PBKDF2 iterations of a keyslot (LUKS2).
    let mut bytes = fixture("luks2-pbkdf2.img");
    edit_luks2_json(&mut bytes, |json| {
        json.replacen("\"iterations\":1000", "\"iterations\":4000000000", 1)
    });
    assert_eq!(reason(open(&bytes)), KDF_TOO_COSTLY);
    // Argon2 memory and passes.
    for (from, to) in [
        ("\"memory\":32", "\"memory\":4000000000"),
        ("\"time\":4", "\"time\":1000000"),
        ("\"cpus\":1", "\"cpus\":1000"),
    ] {
        let mut bytes = fixture("luks2-argon2id.img");
        edit_luks2_json(&mut bytes, |json| {
            assert!(json.contains(from), "{json}");
            // Enough memory for the lanes.
            json.replacen(from, to, 1)
                .replacen("\"memory\":32,", "\"memory\":100000,", 1)
        });
        assert_eq!(reason(open(&bytes)), KDF_TOO_COSTLY, "{to}");
    }
    // The master key digest and the keyslots of LUKS1.
    for at in [164, 208 + 4] {
        let mut bytes = fixture("luks1.img");
        bytes[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        if at == 212 {
            // The second keyslot stays cheap: the volume opens, and the
            // password of the costly keyslot is refused, not called wrong.
            let header = open(&bytes).unwrap();
            let error = header
                .unlock(&mut Cursor::new(&bytes), b"secret", &CancelToken::default())
                .unwrap_err();
            assert!(
                matches!(&error, UnlockError::Disk(DiskError::Refused(refusal)) if refusal.message == KDF_TOO_COSTLY),
                "{error}"
            );
            header
                .unlock(&mut Cursor::new(&bytes), b"other", &CancelToken::default())
                .unwrap();
        } else {
            assert_eq!(reason(open(&bytes)), KDF_TOO_COSTLY);
        }
    }
}

#[test]
fn refusals_say_why() {
    let reason = |bytes: &[u8]| match open(bytes) {
        Err(DiskError::Refused(refusal)) => {
            assert_eq!(refusal.category, crate::archive::vdisk::Category::Encrypted);
            refusal.message
        }
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("opened"),
    };
    let edited = |name: &str, from: &str, to: &str| {
        let mut bytes = fixture(name);
        edit_luks2_json(&mut bytes, |json| {
            assert!(json.contains(from), "{json}");
            json.replacen(from, to, 1)
        });
        bytes
    };
    assert_eq!(
        reason(&edited(
            "luks2-pbkdf2.img",
            "\"encryption\":\"aes-xts-plain64\",\"sector_size\"",
            "\"encryption\":\"serpent-xts-plain64\",\"sector_size\""
        )),
        super::super::cipher::UNSUPPORTED_CIPHER
    );
    assert_eq!(
        reason(&edited(
            "luks2-pbkdf2.img",
            "\"offset\":\"524288\"",
            "\"offset\":\"0\""
        )),
        DETACHED_MESSAGE
    );
    assert_eq!(
        reason(&edited(
            "luks2-pbkdf2.img",
            "\"config\":{",
            "\"config\":{\"requirements\":{\"mandatory\":[\"online-reencrypt-v2\"]},"
        )),
        REENCRYPTION_MESSAGE
    );
    assert_eq!(
        reason(&edited(
            "luks2-argon2id.img",
            "\"type\":\"argon2id\"",
            "\"type\":\"scrypt\""
        )),
        kdf::UNSUPPORTED_KDF
    );
    let mut luks1 = fixture("luks1.img");
    luks1[8..11].copy_from_slice(b"twf");
    assert_eq!(reason(&luks1), super::super::cipher::UNSUPPORTED_CIPHER);
    let mut luks1 = fixture("luks1.img");
    luks1[72..76].copy_from_slice(b"md5\0");
    assert_eq!(reason(&luks1), kdf::UNSUPPORTED_HASH);
    let mut version = fixture("luks1.img");
    version[7] = 3;
    assert_eq!(reason(&version), UNSUPPORTED_MESSAGE);
    // `cryptsetup luksFormat --integrity hmac-sha256` (the volume key holds
    // the HMAC key too: 96 bytes).
    let integrity = edited(
        "luks2-pbkdf2.img",
        "\"encryption\":\"aes-xts-plain64\",\"sector_size\":512",
        "\"encryption\":\"aes-xts-plain64\",\"sector_size\":512,\"integrity\":\
         {\"type\":\"hmac(sha256)\",\"journal_encryption\":\"none\",\
         \"journal_integrity\":\"none\"}",
    );
    assert_eq!(reason(&integrity), INTEGRITY_MESSAGE);
    // `--cipher aes-gcm-random --integrity aead`.
    let aead = edited(
        "luks2-pbkdf2.img",
        "\"encryption\":\"aes-xts-plain64\",\"sector_size\":512",
        "\"encryption\":\"aes-gcm-random\",\"sector_size\":512,\"integrity\":\
         {\"type\":\"aead\",\"journal_encryption\":\"none\",\"journal_integrity\":\"none\"}",
    );
    assert_eq!(reason(&aead), INTEGRITY_MESSAGE);
    // `cryptsetup luksFormat --hw-opal` (2.7): the drive encrypts as well,
    // or only (`--hw-opal-only`).
    for (segment, requirement) in [
        (
            "hw-opal-crypt",
            "\"requirements\":{\"mandatory\":[\"opal\"]},",
        ),
        ("hw-opal", "\"requirements\":{\"mandatory\":[\"opal\"]},"),
        ("hw-opal-crypt", ""),
    ] {
        let mut bytes = fixture("luks2-pbkdf2.img");
        edit_luks2_json(&mut bytes, |json| {
            json.replacen("\"type\":\"crypt\"", &format!("\"type\":\"{segment}\""), 1)
                .replacen("\"config\":{", &format!("\"config\":{{{requirement}"), 1)
        });
        assert_eq!(reason(&bytes), OPAL_MESSAGE, "{segment} {requirement}");
    }
    // Requirements cryptsetup may add later are not taken for a
    // reencryption.
    assert_eq!(
        reason(&edited(
            "luks2-pbkdf2.img",
            "\"config\":{",
            "\"config\":{\"requirements\":{\"mandatory\":[\"something-new\"]},"
        )),
        UNSUPPORTED_MESSAGE
    );
    for requirement in [
        "offline-reencrypt",
        "online-reencrypt",
        "online-reencrypt-v3",
    ] {
        let bytes = edited(
            "luks2-pbkdf2.img",
            "\"config\":{",
            &format!("\"config\":{{\"requirements\":{{\"mandatory\":[\"{requirement}\"]}},"),
        );
        assert_eq!(reason(&bytes), REENCRYPTION_MESSAGE, "{requirement}");
    }
    // Keyslot areas with a key size their cipher has not.
    for (from, to) in [
        ("\"key_size\":64", "\"key_size\":40"),
        ("\"key_size\":64", "\"key_size\":0"),
        ("\"key_size\":64", "\"key_size\":4294967295"),
        ("\"key_size\":32,", "\"key_size\":4294967295,"),
    ] {
        let bytes = edited("luks2-reencrypted.img", from, to);
        assert_eq!(
            reason(&bytes),
            super::super::cipher::UNSUPPORTED_CIPHER,
            "{to}"
        );
    }
}

/// `cryptsetup reencrypt --cipher aes-cbc-essiv:sha256 --key-size 256` of a
/// volume made with the default AES-XTS-plain64 (512 bits): the keyslot
/// holds the 256-bit volume key, its area stays encrypted with AES-XTS and a
/// 512-bit key derived from the password.
#[test]
fn reencrypted_volumes_open_with_keyslot_areas_of_another_key_size() {
    let bytes = fixture("luks2-reencrypted.img");
    let header = open(&bytes).unwrap();
    assert_eq!(header.key_bytes, 32);
    assert_eq!(
        header.cipher,
        CipherSpec::parse("aes-cbc-essiv:sha256").unwrap()
    );
    let [slot] = &header.keyslots[..] else {
        panic!("{:?}", header.keyslots);
    };
    assert_eq!(slot.cipher, CipherSpec::parse("aes-xts-plain64").unwrap());
    assert_eq!((slot.area_key_bytes, slot.key_bytes), (64, 32));
    assert_eq!(slot.material_len, 32 * 4000);
    // Deriving a key of the volume key's size does not open it.
    let mut wrong = header.clone();
    wrong.keyslots[0].area_key_bytes = 32;
    assert!(matches!(
        wrong.unlock(&mut Cursor::new(&bytes), b"secret", &CancelToken::default()),
        Err(UnlockError::WrongPassword)
    ));
    // The volume key opens the data.
    let decryption = unlock(&bytes, "secret").unwrap();
    assert_eq!(
        files(&decrypted(&bytes, decryption)),
        vec![
            ("Docs/notes.txt".to_owned(), b"an encrypted note\n".to_vec()),
            ("README.TXT".to_owned(), b"hello from LUKS\n".to_vec()),
        ]
    );
}

/// Rewrites the only keyslot area of the LUKS2 volume `bytes` (password
/// `secret`, area cipher `old_cipher`) so that it is encrypted with `cipher`
/// and a key of `key_size` bytes, and its JSON says so; the master key and
/// its digest stay.
fn reencrypt_keyslot_area(bytes: &mut [u8], old_cipher: &str, cipher: &str, key_size: usize) {
    let header = open(bytes).unwrap();
    let [slot] = &header.keyslots[..] else {
        panic!("{:?}", header.keyslots);
    };
    let cancel = CancelToken::default();
    let sectors = slot.material_len.div_ceil(512) as usize * 512;
    let at = slot.material as usize;
    let area = &mut bytes[at..at + sectors];
    let mut derived = vec![0; slot.area_key_bytes];
    slot.kdf.derive(b"secret", &mut derived, &cancel).unwrap();
    let old = Decryption {
        cipher: slot.cipher.cipher(&derived).unwrap(),
        sector_size: 512,
        iv_unit: 512,
        iv_offset: 0,
    };
    old.decrypt_at(0, area);
    let spec = CipherSpec::parse(cipher).unwrap();
    let mut derived = vec![0; key_size];
    slot.kdf.derive(b"secret", &mut derived, &cancel).unwrap();
    let new = Decryption {
        cipher: spec.cipher(&derived).unwrap(),
        sector_size: 512,
        iv_unit: 512,
        iv_offset: 0,
    };
    new.encrypt_at(0, area).unwrap();
    let from = format!(
        "\"encryption\":\"{old_cipher}\",\"key_size\":{}}}",
        slot.area_key_bytes
    );
    let to = format!("\"encryption\":\"{cipher}\",\"key_size\":{key_size}}}");
    edit_luks2_json(bytes, |json| {
        assert!(json.contains(&from), "{json}");
        json.replacen(&from, &to, 1)
    });
}

/// Keyslot areas whose cipher and key size differ from the volume's, both
/// ways (as `--keyslot-cipher` and `--keyslot-key-size` make them), open
/// and read the volume.
#[test]
fn keyslot_areas_with_their_own_cipher_and_key_size_open() {
    for (name, old, cipher, key_size) in [
        // A 256-bit XTS volume key in an area with a 512-bit XTS key.
        ("luks2-pbkdf2.img", "aes-xts-plain64", "aes-xts-plain64", 64),
        // ... with a 384-bit XTS key (two AES-192 keys).
        ("luks2-pbkdf2.img", "aes-xts-plain64", "aes-xts-plain64", 48),
        // ... in an area with a 128-bit CBC key.
        (
            "luks2-pbkdf2.img",
            "aes-xts-plain64",
            "aes-cbc-essiv:sha256",
            16,
        ),
        // A 128-bit CBC volume key (Argon2id) in an area with a 192-bit key.
        (
            "luks2-argon2id.img",
            "aes-cbc-plain64",
            "aes-cbc-plain64",
            24,
        ),
        // The reencrypted volume's area at the volume key's size.
        (
            "luks2-reencrypted.img",
            "aes-xts-plain64",
            "aes-xts-plain64",
            32,
        ),
    ] {
        let mut bytes = fixture(name);
        reencrypt_keyslot_area(&mut bytes, old, cipher, key_size);
        let header = open(&bytes).unwrap();
        assert_eq!(header.keyslots[0].area_key_bytes, key_size, "{name}");
        let decryption =
            unlock(&bytes, "secret").unwrap_or_else(|error| panic!("{name} {cipher}: {error}"));
        assert_eq!(files(&decrypted(&bytes, decryption)).len(), 2, "{name}");
        assert!(
            matches!(unlock(&bytes, "other"), Err(UnlockError::WrongPassword)),
            "{name}"
        );
    }
}

#[test]
fn a_damaged_primary_luks2_header_falls_back_to_the_secondary() {
    let mut bytes = fixture("luks2-pbkdf2.img");
    bytes[4096 + 10] ^= 0xFF;
    unlock(&bytes, "secret").unwrap();
    // Both damaged: refused.
    let size = u64::from_be_bytes(bytes[8..16].try_into().unwrap()) as usize;
    bytes[size + 4096 + 10] ^= 0xFF;
    assert!(matches!(open(&bytes), Err(DiskError::Invalid(_))));
    // A newer secondary copy wins.
    let mut bytes = fixture("luks2-pbkdf2.img");
    bytes[size + 16..size + 24].copy_from_slice(&u64::MAX.to_be_bytes());
    edit_secondary_only(&mut bytes, size);
    assert!(
        matches!(open(&bytes), Err(DiskError::Refused(refusal)) if refusal.message == DETACHED_MESSAGE)
    );
}

/// Points the segment of the secondary copy (only) to offset 0.
fn edit_secondary_only(bytes: &mut [u8], size: usize) {
    let json = &bytes[size + 4096..2 * size];
    let end = json.iter().position(|byte| *byte == 0).unwrap();
    let text = std::str::from_utf8(&json[..end]).unwrap().replacen(
        "\"offset\":\"524288\"",
        "\"offset\":\"0\"",
        1,
    );
    let area = &mut bytes[size + 4096..2 * size];
    area.fill(0);
    area[..text.len()].copy_from_slice(text.as_bytes());
    fix_luks2_checksum(&mut bytes[size..2 * size]);
}

fn small_limits() -> KdfLimits {
    KdfLimits {
        pbkdf2_iterations: 2000,
        argon2_memory_kib: 64,
        argon2_passes: 8,
        argon2_lanes: 2,
        argon2_work: 512,
    }
}

/// Opens and unlocks `bytes` with small KDF limits; never panics.
fn try_everything(bytes: &[u8]) {
    let len = bytes.len() as u64;
    if let Ok(header) = open_with(&mut Cursor::new(bytes), len, small_limits()) {
        for password in ["secret", "wrong"] {
            if let Ok(decryption) = header.unlock(
                &mut Cursor::new(bytes),
                password.as_bytes(),
                &CancelToken::default(),
            ) {
                let payload = header.payload();
                assert!(payload.offset.checked_add(payload.len).unwrap() <= len);
                let mut reader = DecryptingReader::new(Cursor::new(bytes), payload, decryption);
                let mut sector = vec![0; 4096];
                let _ = reader.read(&mut sector);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn damaged_headers_never_panic(
        fixture_index in 0..FIXTURES.len(),
        flips in proptest::collection::vec((0..36_864_usize, any::<u8>()), 1..8),
        cut in proptest::option::of(0..600_000_usize),
    ) {
        let mut bytes = fixture(FIXTURES[fixture_index].0);
        for (at, value) in flips {
            if at < bytes.len() {
                bytes[at] ^= value | 1;
            }
        }
        if let Some(cut) = cut {
            bytes.truncate(cut);
        }
        try_everything(&bytes);
    }

    #[test]
    fn damaged_luks2_metadata_never_panics(
        fixture_index in 1..FIXTURES.len(),
        flips in proptest::collection::vec((0..2048_usize, 0x20..0x7F_u8), 1..6),
    ) {
        let mut bytes = fixture(FIXTURES[fixture_index].0);
        let size = u64::from_be_bytes(bytes[8..16].try_into().unwrap()) as usize;
        for (at, value) in flips {
            let at = 4096 + at;
            if bytes[at] != 0 {
                bytes[at] = value;
            }
        }
        fix_luks2_checksum(&mut bytes[..size]);
        try_everything(&bytes);
    }

    #[test]
    fn damaged_luks1_headers_never_panic(
        flips in proptest::collection::vec((0..LUKS1_HEADER, any::<u8>()), 1..6),
    ) {
        let mut bytes = fixture("luks1.img");
        for (at, value) in flips {
            bytes[at] = value;
        }
        try_everything(&bytes);
    }
}

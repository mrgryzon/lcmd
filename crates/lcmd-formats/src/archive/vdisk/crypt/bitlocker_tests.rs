#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read};
use std::sync::OnceLock;

use proptest::prelude::*;

use super::super::DecryptingReader;
use super::*;
use crate::archive::vdisk::test_fixtures;
use crate::archive::vdisk::{FileSystem, ScanLimits, VolumeEntryKind, identify};

/// The fixtures made by `bitlocker_make.py` (see the fixtures README) whose
/// password is `secret`, with the method they use and how many bytes of them
/// are encrypted (`None`: all).
const PASSWORD_FIXTURES: [(&str, Method, Option<u64>); 5] = [
    ("bitlocker-xts128.img", Method::Xts128, None),
    ("bitlocker-elephant256.img", Method::Elephant256, None),
    ("bitlocker-xts256-partial.img", Method::Xts256, Some(20480)),
    (
        "bitlocker-elephant128-partial.img",
        Method::Elephant128,
        Some(16384),
    ),
    ("bitlocker-cbc256-partial.img", Method::Cbc256, Some(16384)),
];
/// AES-CBC-128, `BitLocker` To Go layout, a clear key protector.
const CLEAR_FIXTURE: &str = "bitlocker-cbc128-clear.img";
/// The recovery password of `bitlocker-xts128.img`.
const RECOVERY: &str = "111111-222222-333333-444444-555555-666666-077770-088880";
/// The size of the FAT volume inside every fixture.
const FAT_SIZE: usize = 40 * 1024;

fn fixture(name: &str) -> Vec<u8> {
    test_fixtures::vdisk(name)
}

fn open_bytes(bytes: &[u8]) -> Result<BitLockerVolume, DiskError> {
    open(&mut Cursor::new(bytes), bytes.len() as u64)
}

fn unlock(bytes: &[u8], password: &str) -> Result<Decryption, UnlockError> {
    open_bytes(bytes)?.unlock(
        &mut Cursor::new(bytes),
        password.as_bytes(),
        &CancelToken::default(),
    )
}

/// The decrypted volume of `bytes`.
fn decrypted(bytes: &[u8], decryption: Decryption) -> Vec<u8> {
    let header = open_bytes(bytes).unwrap();
    let mut reader = DecryptingReader::new(Cursor::new(bytes), header.payload(), decryption);
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    out
}

/// Unlocks `name` with `secret` once per test run (each unlock stretches the
/// key a million times) and returns its decrypted volume.
fn unlocked(name: &str) -> Vec<u8> {
    type Volumes = std::sync::Mutex<Vec<(String, Vec<u8>)>>;
    static VOLUMES: OnceLock<Volumes> = OnceLock::new();
    let volumes = VOLUMES.get_or_init(Default::default);
    if let Some((_, volume)) = volumes
        .lock()
        .unwrap()
        .iter()
        .find(|(known, _)| known == name)
    {
        return volume.clone();
    }
    let bytes = fixture(name);
    let decryption = unlock(&bytes, "secret").unwrap_or_else(|error| panic!("{name}: {error}"));
    let volume = decrypted(&bytes, decryption);
    volumes
        .lock()
        .unwrap()
        .push((name.to_owned(), volume.clone()));
    volume
}

/// The files of the FAT volume `volume`, with their contents.
fn files(volume: &[u8]) -> Vec<(String, Vec<u8>)> {
    let region = Region::whole(FAT_SIZE as u64);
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

/// The numbers 1 to 2000, one per line (`seq 1 2000`).
fn big_text() -> Vec<u8> {
    (1..=2000_u32)
        .flat_map(|number| format!("{number}\n").into_bytes())
        .collect()
}

/// Checks that `volume` is the fixtures' FAT volume followed by zeros.
fn assert_fat_volume(volume: &[u8], name: &str) {
    // The original boot sector, read from where BitLocker moved it.
    assert_eq!(&volume[3..11], b"mkfs.fat", "{name}");
    assert_eq!(&volume[510..512], &[0x55, 0xAA], "{name}");
    assert_eq!(
        files(volume),
        vec![
            ("BIG.TXT".to_owned(), big_text()),
            ("Docs/notes.txt".to_owned(), b"an encrypted note\n".to_vec()),
            ("README.TXT".to_owned(), b"hello from BitLocker\n".to_vec()),
        ],
        "{name}"
    );
    // The moved header's place and the metadata areas read as zeros.
    assert!(volume[FAT_SIZE..].iter().all(|byte| *byte == 0), "{name}");
}

fn probe_name(bytes: &[u8]) -> Option<&'static str> {
    let mut reader = Cursor::new(bytes);
    let mut probe = VolumeProbe::new(&bytes[..4096], bytes.len() as u64, &mut reader);
    BitLocker.identify(&mut probe).unwrap()
}

#[test]
fn every_cipher_method_unlocks_with_the_password() {
    for (name, method, encrypted) in PASSWORD_FIXTURES {
        let bytes = fixture(name);
        assert_eq!(probe_name(&bytes), Some("BitLocker"), "{name}");
        assert!(BitLocker.bare_volume(&bytes[..1024], bytes.len() as u64));
        // Sector 0 holds the BitLocker header, not the FAT boot sector.
        assert_eq!(&bytes[3..11], SIGNATURE, "{name}");
        let header = open_bytes(&bytes).unwrap();
        assert_eq!(header.method, method, "{name}");
        assert!(header.needs_password(), "{name}");
        assert_eq!(
            header.encrypted_size,
            encrypted.unwrap_or(bytes.len() as u64),
            "{name}"
        );
        assert_eq!(
            header.payload(),
            Region {
                offset: 0,
                len: bytes.len() as u64
            }
        );
        let volume = unlocked(name);
        assert_eq!(volume.len(), bytes.len(), "{name}");
        assert_fat_volume(&volume, name);
    }
}

#[test]
fn partly_encrypted_volumes_keep_the_rest_in_plain() {
    // Encrypted below 20 KiB: the rest of the FAT volume is stored in plain,
    // and so is the moved header (above it).
    let bytes = fixture("bitlocker-xts256-partial.img");
    let volume = unlocked("bitlocker-xts256-partial.img");
    assert_eq!(&volume[20480..FAT_SIZE], &bytes[20480..FAT_SIZE]);
    assert_eq!(&volume[..16 * 512], &bytes[FAT_SIZE..FAT_SIZE + 16 * 512]);
    assert_ne!(&volume[16 * 512..20480], &bytes[16 * 512..20480]);
    // Fully encrypted: nothing of the FAT volume is in plain on disk.
    let bytes = fixture("bitlocker-xts128.img");
    let volume = unlocked("bitlocker-xts128.img");
    assert_ne!(&volume[16 * 512..17 * 512], &bytes[16 * 512..17 * 512]);
    assert_ne!(&volume[..512], &bytes[FAT_SIZE..FAT_SIZE + 512]);
}

#[test]
fn recovery_passwords_unlock_with_or_without_dashes() {
    let bytes = fixture("bitlocker-xts128.img");
    let compact: String = RECOVERY.chars().filter(|c| *c != '-').collect();
    let spaced = RECOVERY.replace('-', " ");
    for password in [RECOVERY, &compact, &format!(" {spaced}\n")] {
        let decryption = unlock(&bytes, password).unwrap_or_else(|error| panic!("{error}"));
        assert_fat_volume(&decrypted(&bytes, decryption), password);
    }
}

#[test]
fn wrong_passwords_and_recovery_passwords_are_wrong() {
    let bytes = fixture("bitlocker-xts128.img");
    // A well-formed recovery password that is not this volume's.
    let other = "111111-222222-333333-444444-555555-666666-077770-000000";
    for password in ["wrong", "Secret", other, ""] {
        assert!(
            matches!(unlock(&bytes, password), Err(UnlockError::WrongPassword)),
            "{password}"
        );
    }
    // The numbers of a recovery password are multiples of 11 below 720896.
    assert!(recovery_hash(RECOVERY).is_some());
    assert!(recovery_hash("111111-222222-333333-444444-555555-666666-077770-088881").is_none());
    assert!(recovery_hash("111111-222222-333333-444444-555555-666666-777777-088880").is_none());
    assert!(recovery_hash("111111-222222-333333-444444-555555-666666-077770").is_none());
    assert!(recovery_hash("11111a-222222-333333-444444-555555-666666-077770-088880").is_none());
}

#[test]
fn clear_keys_unlock_without_a_password() {
    let bytes = fixture(CLEAR_FIXTURE);
    // BitLocker To Go: a FAT32 boot sector, the BitLocker GUID at 0x1A8.
    assert_eq!(&bytes[3..11], TO_GO_SIGNATURE);
    assert_eq!(probe_name(&bytes), Some("BitLocker"));
    let header = open_bytes(&bytes).unwrap();
    assert_eq!(header.layout, Layout::ToGo);
    assert_eq!(header.method, Method::Cbc128);
    assert!(!header.needs_password());
    for password in ["", "anything"] {
        let decryption = unlock(&bytes, password).unwrap();
        assert_fat_volume(&decrypted(&bytes, decryption), CLEAR_FIXTURE);
    }
    // Identified as BitLocker, not as the FAT32 volume its header looks like.
    let file_system = identify(&mut Cursor::new(&bytes), Region::whole(bytes.len() as u64));
    assert!(
        matches!(
            file_system,
            Ok(FileSystem::Encrypted {
                name: "BitLocker",
                ..
            })
        ),
        "{file_system:?}"
    );
}

#[test]
fn unlocking_can_be_cancelled() {
    let bytes = fixture("bitlocker-xts128.img");
    let cancel = CancelToken::default();
    cancel.cancel();
    let error = open_bytes(&bytes)
        .unwrap()
        .unlock(&mut Cursor::new(&bytes), b"secret", &cancel)
        .unwrap_err();
    assert!(
        matches!(error, UnlockError::Disk(DiskError::Cancelled)),
        "{error}"
    );
    let salt = [0; 16];
    assert!(matches!(
        stretch(&[0; 32], &salt, 100_000, &cancel),
        Err(DiskError::Cancelled)
    ));
}

/// The FVEK and the clear key the generator derives (see `seeded` in
/// `bitlocker_make.py`).
fn seeded(label: &str, size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut counter = 0;
    while out.len() < size {
        out.extend_from_slice(&Sha256::digest(
            format!("lcmd bitlocker fixture {label} {counter}").as_bytes(),
        ));
        counter += 1;
    }
    out.truncate(size);
    out
}

#[test]
fn key_material_is_not_in_debug_output_or_errors() {
    let bytes = fixture(CLEAR_FIXTURE);
    let header = open_bytes(&bytes).unwrap();
    let debug = format!("{header:?}");
    let clear = seeded("clear key", 32);
    let fvek = seeded("fvek cbc128", 16);
    for secret in [&clear, &fvek] {
        assert!(
            !debug.contains(&format!("{:?}", &secret[..4])[1..10]),
            "{debug}"
        );
        assert!(
            !debug.contains(&format!("{:02x}{:02x}", secret[0], secret[1])),
            "{debug}"
        );
    }
    assert!(debug.contains("clear key"), "{debug}");
    let decryption = unlock(&bytes, "").unwrap();
    let debug = format!("{decryption:?}");
    assert!(debug.contains("BitLockerSectors"), "{debug}");
    assert!(
        !debug.contains("engine") && !debug.contains("zeros"),
        "{debug}"
    );
    assert!(
        !debug.contains(&format!("{:?}", &fvek[..4])[1..10]),
        "{debug}"
    );
    // Neither do the errors of a password fixture.
    let bytes = fixture("bitlocker-xts128.img");
    let error = unlock(&bytes, "wrong").unwrap_err().to_string();
    assert!(
        !error.contains("wrong") || error == "wrong password",
        "{error}"
    );
}

/// `bytes` with the CRC-32 validations of its three metadata blocks redone
/// (after an edit), at the offsets of the Windows 7 or To Go header.
fn fix_checksums(bytes: &mut [u8]) {
    let layout = Layout::of(&bytes[..512]).unwrap();
    let at = layout.offsets_at();
    for index in 0..3 {
        let offset = le64(bytes, at + 8 * index) as usize;
        let checked = usize::from(le16(bytes, offset + 8)) * 16;
        let crc = crc32fast::hash(&bytes[offset..offset + checked]);
        bytes[offset + checked + 4..offset + checked + 8].copy_from_slice(&crc.to_le_bytes());
    }
}

/// The offsets of the three metadata blocks of `bytes`.
fn blocks(bytes: &[u8]) -> [usize; 3] {
    let at = Layout::of(&bytes[..512]).unwrap().offsets_at();
    [0, 1, 2].map(|index| le64(bytes, at + 8 * index) as usize)
}

/// Every entry of `block` (top level and VMK properties) whose type and
/// value type match: their offsets in `bytes`.
fn entries_at(bytes: &[u8], block: usize, kind: u16, value: u16) -> Vec<usize> {
    let size = le32(bytes, block + 64) as usize;
    let mut found = Vec::new();
    let mut at = block + 112;
    while at + 8 <= block + 64 + size {
        let len = usize::from(le16(bytes, at));
        if len == 0 {
            break;
        }
        if le16(bytes, at + 2) == kind && le16(bytes, at + 4) == value {
            found.push(at);
        }
        at += len;
    }
    found
}

fn refusal(error: DiskError) -> Refusal {
    match error {
        DiskError::Refused(refusal) => *refusal,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn refusals_say_why() {
    let original = fixture(CLEAR_FIXTURE);
    // Windows Vista: another boot entry point.
    let mut bytes = original.clone();
    bytes[..3].copy_from_slice(&BOOT_VISTA);
    bytes[3..11].copy_from_slice(SIGNATURE);
    assert_eq!(probe_name(&bytes), Some("BitLocker"));
    let vista = refusal(open_bytes(&bytes).unwrap_err());
    assert_eq!(vista.category, Category::Encrypted);
    assert_eq!(vista.message, VISTA_MESSAGE);
    // Metadata version 1 (Vista) behind a Windows 7 header.
    let mut bytes = original.clone();
    for block in blocks(&bytes) {
        bytes[block + 10] = 1;
    }
    assert_eq!(
        refusal(open_bytes(&bytes).unwrap_err()).message,
        VISTA_MESSAGE
    );
    // An unknown encryption method: named with its raw value.
    let mut bytes = original.clone();
    for block in blocks(&bytes) {
        bytes[block + 100..block + 102].copy_from_slice(&0x8009_u16.to_le_bytes());
    }
    fix_checksums(&mut bytes);
    let method = refusal(open_bytes(&bytes).unwrap_err());
    assert_eq!(method.message, METHOD_MESSAGE);
    assert_eq!(method.items, vec![Item::new("encryption method", "0x8009")]);
    // Only a TPM protector: refused before any password, with what it has.
    let mut bytes = original.clone();
    for block in blocks(&bytes) {
        for vmk in entries_at(&bytes, block, 2, 8) {
            bytes[vmk + 34..vmk + 36].copy_from_slice(&0x0100_u16.to_le_bytes());
        }
    }
    fix_checksums(&mut bytes);
    let tpm = refusal(open_bytes(&bytes).unwrap_err());
    assert_eq!(tpm.category, Category::Encrypted);
    assert_eq!(tpm.message, NO_PROTECTOR_MESSAGE);
    assert_eq!(tpm.items, vec![Item::new("VMK protection", "0x0100 (TPM)")]);
    // The diagnosis of such a volume lists them, and its facts.
    let volume = super::super::super::Volume {
        folder: String::new(),
        partition: None,
        region: Region::whole(bytes.len() as u64),
        file_system: FileSystem::Encrypted {
            format: &BitLocker,
            name: "BitLocker",
        },
        unreadable: None,
        layers: Vec::new(),
        group: None,
        refusal: None,
        logical: None,
        devices: None,
    };
    let diagnosis = super::super::super::diagnose(
        &mut Cursor::new(&bytes),
        &volume,
        Some(&open_bytes(&bytes).unwrap_err()),
    );
    assert_eq!(diagnosis.items, tpm.items);
    let fact = |label: &str| {
        diagnosis
            .facts
            .iter()
            .find(|fact| fact.label == label)
            .map(|fact| fact.value.clone())
    };
    assert_eq!(fact("Version").as_deref(), Some("BitLocker To Go"));
    assert_eq!(fact("Encryption").as_deref(), Some("AES-CBC 128-bit"));
    assert_eq!(fact("Key protectors").as_deref(), Some("TPM"));
}

#[test]
fn facts_name_the_version_method_and_protectors() {
    let bytes = fixture("bitlocker-xts128.img");
    let mut reader = Cursor::new(&bytes);
    let mut probe = VolumeProbe::new(&bytes[..4096], bytes.len() as u64, &mut reader);
    let found: Vec<(String, String)> = facts(&mut probe)
        .unwrap()
        .into_iter()
        .map(|fact| (fact.label.to_owned(), fact.value))
        .collect();
    let expected = [
        ("Version", "Windows 7 or later"),
        ("Sector size", "512 bytes"),
        ("Encryption", "AES-XTS 128-bit"),
        ("Key protectors", "password, recovery password"),
    ];
    assert_eq!(
        found,
        expected.map(|(label, value)| (label.to_owned(), value.to_owned()))
    );
    let bytes = fixture("bitlocker-xts256-partial.img");
    let mut reader = Cursor::new(&bytes);
    let mut probe = VolumeProbe::new(&bytes[..4096], bytes.len() as u64, &mut reader);
    let found = facts(&mut probe).unwrap();
    assert!(
        found
            .iter()
            .any(|fact| fact.label == "Encrypted" && fact.value == "20480 of 245760 bytes"),
        "{found:?}"
    );
}

#[test]
fn a_damaged_first_metadata_block_falls_back_to_the_next() {
    let mut bytes = fixture(CLEAR_FIXTURE);
    let [first, second, _] = blocks(&bytes);
    // A broken CRC only: another block whose CRC matches is preferred.
    bytes[first + 200] ^= 0xFF;
    let header = open_bytes(&bytes).unwrap();
    assert_eq!(header.method, Method::Cbc128);
    // No signature: the second block counts.
    bytes[first..first + 8].fill(0);
    assert!(unlock(&bytes, "").is_ok());
    // Only damaged blocks: still opened from one that parses.
    bytes[second + 200] ^= 0xFF;
    let third = blocks(&bytes)[2];
    bytes[third + 200] ^= 0xFF;
    assert!(open_bytes(&bytes).is_ok());
    // No block at all: damaged.
    for block in blocks(&bytes) {
        bytes[block..block + 8].fill(0);
    }
    assert!(matches!(open_bytes(&bytes), Err(DiskError::Invalid(_))));
}

#[test]
fn placements_move_hide_and_leave_plain() {
    let bytes = fixture("bitlocker-xts256-partial.img");
    let header = open_bytes(&bytes).unwrap();
    let decryption = unlock(&bytes, "secret").unwrap();
    let cipher = decryption.cipher;
    assert!(cipher.moves_sectors());
    let moved = FAT_SIZE as u64;
    assert_eq!(
        header.moved,
        Region {
            offset: moved,
            len: 8192
        }
    );
    // The first 16 sectors come from the moved header (in plain here: it lies
    // above the encrypted part).
    assert_eq!(cipher.placement(0), Placement::Plain(moved));
    assert_eq!(
        cipher.placement(15 * 512),
        Placement::Plain(moved + 15 * 512)
    );
    assert_eq!(cipher.placement(16 * 512), Placement::Encrypted(16 * 512));
    assert_eq!(cipher.placement(20480), Placement::Plain(20480));
    // The moved header's own place and the metadata areas read as zeros.
    assert_eq!(cipher.placement(moved), Placement::Zero);
    for block in blocks(&bytes) {
        assert_eq!(cipher.placement(block as u64), Placement::Zero);
        assert_eq!(
            cipher.placement(block as u64 + METADATA_AREA - 512),
            Placement::Zero
        );
    }
}

#[test]
fn stretching_matches_the_reference() {
    // The key stretching of a fixed hash and salt, as cryptsetup and
    // bitlocker_make.py compute it, over fewer rounds (each round hashes
    // {last, initial, salt, round number}).
    let initial = [1; 32];
    let salt = [2; 16];
    let mut last = [0_u8; 32];
    for count in 0..3_u64 {
        let mut data = Vec::new();
        data.extend_from_slice(&last);
        data.extend_from_slice(&initial);
        data.extend_from_slice(&salt);
        data.extend_from_slice(&count.to_le_bytes());
        last = Sha256::digest(&data).into();
    }
    assert_eq!(
        *stretch(&initial, &salt, 3, &CancelToken::default()).unwrap(),
        last
    );
    // A password is hashed twice as UTF-16LE.
    let utf16: Vec<u8> = "pä".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let twice: [u8; 32] = Sha256::digest(Sha256::digest(&utf16)).into();
    assert_eq!(*password_hash("pä"), twice);
}

/// Opens, describes and (with the clear key, which costs nothing) unlocks
/// and reads `bytes`: none of it may panic.
fn try_everything(bytes: &[u8]) {
    let len = bytes.len() as u64;
    let head = &bytes[..bytes.len().min(4096)];
    let mut reader = Cursor::new(bytes);
    let mut probe = VolumeProbe::new(head, len, &mut reader);
    let _ = BitLocker.identify(&mut probe);
    let _ = facts(&mut probe);
    let _ = BitLocker.bare_volume(head, len);
    let Ok(header) = open_bytes(bytes) else {
        return;
    };
    let _ = header.needs_password();
    if let Ok(decryption) = header.unlock(&mut Cursor::new(bytes), b"", &CancelToken::default()) {
        let mut reader = DecryptingReader::new(Cursor::new(bytes), header.payload(), decryption);
        let mut out = Vec::new();
        let _ = reader.read_to_end(&mut out);
    }
}

fn clear_fixture() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| fixture(CLEAR_FIXTURE))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random bytes in the header sector and the first metadata block, and
    /// a cut image, never panic.
    #[test]
    fn damaged_metadata_never_panics(
        flips in proptest::collection::vec((0..1024_usize, any::<u8>()), 1..8),
        header in proptest::collection::vec((0..512_usize, any::<u8>()), 0..3),
        cut in proptest::option::of(0..245_760_usize),
    ) {
        let mut bytes = clear_fixture().to_vec();
        let [first, ..] = blocks(&bytes);
        for (at, byte) in flips {
            bytes[first + at] = byte;
        }
        for (at, byte) in header {
            bytes[at] = byte;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.max(512));
        }
        try_everything(&bytes);
    }

    /// Damaged metadata whose CRC is right (so that it is believed) never
    /// panics either: sizes, offsets and entries are all checked.
    #[test]
    fn believed_damaged_metadata_never_panics(
        flips in proptest::collection::vec((0..700_usize, any::<u8>()), 1..6),
    ) {
        let mut bytes = clear_fixture().to_vec();
        for block in blocks(&bytes) {
            for (at, byte) in &flips {
                bytes[block + at] = *byte;
            }
        }
        if Layout::of(&bytes[..512]).is_some() {
            let at = Layout::of(&bytes[..512]).unwrap().offsets_at();
            let in_range = (0..3).all(|index| {
                let offset = le64(&bytes, at + 8 * index) as usize;
                offset + 16 * 4096 < bytes.len()
                    && usize::from(le16(&bytes, offset + 8)) * 16 + 8 + offset < bytes.len()
            });
            if in_range {
                fix_checksums(&mut bytes);
            }
        }
        try_everything(&bytes);
    }
}

// ---------------------------------------------------------------------------
// Writing (encrypting).

/// The fully encrypted fixtures with a password, and their methods: their
/// conversion is complete, so they are written.
const WRITABLE_FIXTURES: [(&str, Method); 3] = [
    ("bitlocker-xts128.img", Method::Xts128),
    ("bitlocker-elephant256.img", Method::Elephant256),
    ("bitlocker-cbc128-togo.img", Method::Cbc128),
];

/// The decryption of the fixture `bytes` from its VMK (the generator's
/// seed), without stretching a password.
fn by_vmk(bytes: &[u8]) -> Decryption {
    open_bytes(bytes)
        .unwrap()
        .decryption(&seeded("vmk", 32))
        .unwrap()
        .expect("the VMK opens the FVEK")
}

/// A volume header of `xts128` turned into one of `method` with
/// `sector`-byte sectors, for ciphers of any key.
fn header_of(method: Method, sector: u64) -> BitLockerVolume {
    static HEADER: OnceLock<BitLockerVolume> = OnceLock::new();
    let mut header = HEADER
        .get_or_init(|| open_bytes(&fixture("bitlocker-xts128.img")).unwrap())
        .clone();
    header.method = method;
    header.sector = sector;
    header
}

const METHODS: [Method; 6] = [
    Method::Elephant128,
    Method::Elephant256,
    Method::Cbc128,
    Method::Cbc256,
    Method::Xts128,
    Method::Xts256,
];

#[test]
fn encrypting_reproduces_the_sectors_of_the_fixtures() {
    // bitlocker_make.py encrypts independently of lcmd (checked by
    // cryptsetup and dislocker): every sector of the FAT volume, encrypted
    // again where it is stored, is the fixture's.
    for (name, method) in WRITABLE_FIXTURES {
        let bytes = fixture(name);
        let decryption = by_vmk(&bytes);
        assert_eq!(open_bytes(&bytes).unwrap().method, method);
        let cipher = &decryption.cipher;
        assert!(cipher.can_encrypt(), "{name}");
        assert_eq!(cipher.write_refusal(), None, "{name}");
        let plain = decrypted(&bytes, decryption.clone());
        assert_fat_volume(&plain, name);
        for offset in (0..FAT_SIZE as u64).step_by(512) {
            let Placement::Encrypted(at) = cipher.placement(offset) else {
                panic!("{name}: {offset} not encrypted");
            };
            let mut sector = plain[offset as usize..offset as usize + 512].to_vec();
            assert!(cipher.encrypt(at / 512, &mut sector), "{name}");
            assert!(
                sector[..] == bytes[at as usize..at as usize + 512],
                "{name}: sector {offset} (stored at {at})"
            );
        }
    }
}

#[test]
fn only_volumes_whose_conversion_is_complete_are_written() {
    for (name, expected) in [
        ("bitlocker-xts128.img", None),
        ("bitlocker-elephant256.img", None),
        ("bitlocker-cbc128-togo.img", None),
        (
            "bitlocker-xts256-partial.img",
            Some(ENCRYPTING_WRITE_MESSAGE),
        ),
        (
            "bitlocker-elephant128-partial.img",
            Some(PAUSED_WRITE_MESSAGE),
        ),
        (
            "bitlocker-cbc256-partial.img",
            Some(DECRYPTING_WRITE_MESSAGE),
        ),
        (CLEAR_FIXTURE, Some(SUSPENDED_WRITE_MESSAGE)),
    ] {
        let bytes = fixture(name);
        let decryption = by_vmk(&bytes);
        assert_eq!(decryption.cipher.write_refusal(), expected, "{name}");
        // Every method encrypts, whether the volume is written or not.
        assert!(decryption.can_encrypt(), "{name}");
    }
    assert!(BitLocker.writes());
    // The states (current, next) and the encrypted size.
    let len = 1 << 20;
    assert_eq!(conversion_refusal((4, 4), 0, len, len), None);
    assert_eq!(conversion_refusal((4, 4), 0, len + 512, len), None);
    for (state, size, message) in [
        ((4, 4), len - 512, ENCRYPTING_WRITE_MESSAGE),
        ((2, 4), len, ENCRYPTING_WRITE_MESSAGE),
        ((3, 4), len, ENCRYPTING_WRITE_MESSAGE),
        ((0, 0), len, ENCRYPTING_WRITE_MESSAGE),
        ((2, 1), len, DECRYPTING_WRITE_MESSAGE),
        ((1, 1), 0, DECRYPTING_WRITE_MESSAGE),
        ((5, 4), len, PAUSED_WRITE_MESSAGE),
        ((5, 1), len, PAUSED_WRITE_MESSAGE),
        ((4, 1), len, DECRYPTING_WRITE_MESSAGE),
    ] {
        assert_eq!(
            conversion_refusal(state, 0, size, len),
            Some(message),
            "{state:?} {size}"
        );
    }
    // Windows 8 and later: the flags of the conversion record (their states
    // stay "encrypted" meanwhile).
    for (flags, expected) in [
        (0x0A, None),
        (0x0B, None),
        (0x4A, Some(PAUSED_WRITE_MESSAGE)),
        (0x4B, Some(PAUSED_WRITE_MESSAGE)),
        (0x14A, Some(DECRYPTING_WRITE_MESSAGE)),
        (0x10A, Some(DECRYPTING_WRITE_MESSAGE)),
    ] {
        assert_eq!(
            conversion_refusal((4, 4), flags, len, len),
            expected,
            "0x{flags:X}"
        );
    }
    // The facts say how far the conversion is.
    let bytes = fixture("bitlocker-elephant128-partial.img");
    let mut reader = Cursor::new(&bytes);
    let mut probe = VolumeProbe::new(&bytes[..4096], bytes.len() as u64, &mut reader);
    let found = facts(&mut probe).unwrap();
    assert!(
        found
            .iter()
            .any(|fact| fact.label == "Conversion" && fact.value == "paused (state 5, next 4)"),
        "{found:?}"
    );
}

#[test]
fn writes_into_metadata_or_plain_sectors_are_refused() {
    let bytes = fixture("bitlocker-xts128.img");
    let cipher = by_vmk(&bytes).cipher;
    let moved = FAT_SIZE as u64;
    let len = bytes.len() as u64;
    // The volume's first sectors (stored where they were moved) and the rest
    // of the FAT volume.
    assert_eq!(cipher.range_refusal(0, 512), None);
    assert_eq!(cipher.range_refusal(0, moved), None);
    assert_eq!(cipher.range_refusal(100, 9000), None);
    assert_eq!(cipher.range_refusal(5, 0), None);
    // The moved header's own place and the metadata areas, also in part.
    for (offset, count) in [
        (moved, 512),
        (moved - 512, 1024),
        (moved + 8191, 1),
        (moved + 8192, 512),
        (len - 1, 1),
        (0, len),
    ] {
        assert_eq!(
            cipher.range_refusal(offset, count),
            Some(METADATA_WRITE_MESSAGE),
            "{offset} {count}"
        );
    }
    for block in blocks(&bytes) {
        let block = block as u64;
        assert_eq!(
            cipher.range_refusal(block + METADATA_AREA - 1, 1),
            Some(METADATA_WRITE_MESSAGE)
        );
    }
    assert!(cipher.range_refusal(u64::MAX - 1, 4).is_some());
    // Partly encrypted (below 16 KiB): the plain part, and the first
    // sectors (moved above it), are refused too.
    let bytes = fixture("bitlocker-cbc256-partial.img");
    let cipher = by_vmk(&bytes).cipher;
    assert_eq!(cipher.range_refusal(8192, 8192), None);
    for (offset, count) in [(16384, 512), (16000, 1000), (0, 512), (8000, 400)] {
        assert_eq!(
            cipher.range_refusal(offset, count),
            Some(PLAIN_WRITE_MESSAGE),
            "{offset} {count}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Every method decrypts what it encrypts and encrypts what it decrypts,
    /// for any key, sector number and data, with 512- and 4096-byte sectors.
    #[test]
    fn every_method_round_trips(
        method in 0..METHODS.len(),
        key in proptest::collection::vec(any::<u8>(), 64),
        large in any::<bool>(),
        number in any::<u64>(),
        data in proptest::collection::vec(any::<u8>(), 4096),
    ) {
        let method = METHODS[method];
        let size = if large { 4096 } else { 512 };
        let header = header_of(method, size as u64);
        let key = match method {
            Method::Xts128 => &key[..32],
            _ => &key[..],
        };
        let cipher = header.cipher(key).unwrap();
        prop_assert!(cipher.can_encrypt());
        let data = &data[..size];
        let mut sector = data.to_vec();
        prop_assert!(cipher.encrypt(number, &mut sector));
        prop_assert_ne!(&sector[..], data);
        cipher.decrypt(number, &mut sector);
        prop_assert_eq!(&sector[..], data);
        cipher.decrypt(number, &mut sector);
        prop_assert!(cipher.encrypt(number, &mut sector));
        prop_assert_eq!(&sector[..], data);
        // Another sector number gives other bytes.
        let mut other = data.to_vec();
        prop_assert!(cipher.encrypt(number ^ 1, &mut other));
        let mut again = data.to_vec();
        prop_assert!(cipher.encrypt(number, &mut again));
        prop_assert_ne!(other, again);
    }

    /// The diffusers undo each other on any number of words.
    #[test]
    fn elephant_diffusers_are_inverted(
        words in proptest::collection::vec(any::<u32>(), 8..1024),
    ) {
        let mut mixed = words.clone();
        diffuser_a_inverse(&mut mixed);
        diffuser_b_inverse(&mut mixed);
        diffuser_b(&mut mixed);
        diffuser_a(&mut mixed);
        prop_assert_eq!(&mixed, &words);
    }
}

#[test]
fn encrypting_refuses_partial_blocks() {
    for method in METHODS {
        let cipher = header_of(method, 512)
            .cipher(&[7; 64][..method_key(method)])
            .unwrap();
        for len in [0, 8, 500, 4112] {
            let mut data = vec![1; len];
            assert!(!cipher.encrypt(3, &mut data), "{method:?} {len}");
        }
    }
}

/// The key bytes a method's cipher takes.
fn method_key(method: Method) -> usize {
    match method {
        Method::Xts128 => 32,
        _ => 64,
    }
}

/// A volume in memory, as the device below an encrypting device.
#[derive(Clone, Debug)]
struct Memory(std::sync::Arc<std::sync::Mutex<Cursor<Vec<u8>>>>);

impl std::io::Read for Memory {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().read(buffer)
    }
}

impl std::io::Write for Memory {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        std::io::Write::write(&mut *self.0.lock().unwrap(), buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl std::io::Seek for Memory {
    fn seek(&mut self, from: std::io::SeekFrom) -> std::io::Result<u64> {
        self.0.lock().unwrap().seek(from)
    }
}

impl crate::archive::vdisk::filesystem::VolumeDevice for Memory {
    fn sync(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Opens the damaged volume `bytes`, unlocks it with the fixtures' VMK (no
/// key stretching), and changes its FAT volume (a folder and a file) through
/// an encrypting device: none of it may panic. Whether the change worked.
/// The first sectors (the volume header) and the metadata areas of a volume
/// that opened are never written.
fn try_writing(bytes: &[u8]) -> bool {
    let Ok(header) = open_bytes(bytes) else {
        return false;
    };
    let memory = Memory(std::sync::Arc::new(std::sync::Mutex::new(Cursor::new(
        bytes.to_vec(),
    ))));
    let written = write_through(bytes, &header, memory.clone());
    let after = memory.0.lock().unwrap().get_ref().clone();
    assert_eq!(after.len(), bytes.len());
    let kept = |region: Region| {
        let start = (region.offset as usize).min(bytes.len());
        let end = (region.offset.saturating_add(region.len) as usize).min(bytes.len());
        bytes[start..end] == after[start..end]
    };
    assert!(
        kept(Region {
            offset: 0,
            len: header.moved.len
        }),
        "header written"
    );
    // The metadata areas (the moved header's place holds the first sectors,
    // written there).
    for area in &header.areas {
        assert!(kept(*area), "metadata written: {area:?}");
    }
    written
}

fn write_through(bytes: &[u8], header: &BitLockerVolume, memory: Memory) -> bool {
    use crate::archive::vdisk::filesystem::VolumeDevice;
    use crate::archive::writable::FileWrite;
    use std::io::{Seek, SeekFrom};
    let Ok(Some(decryption)) = header.decryption(&seeded("vmk", 32)) else {
        return false;
    };
    let mut plain = Vec::new();
    let mut reader =
        DecryptingReader::new(Cursor::new(bytes), header.payload(), decryption.clone());
    if reader.read_to_end(&mut plain).is_err() {
        return false;
    }
    let region = Region::whole(plain.len() as u64);
    let Ok(FileSystem::Readable { driver, .. }) = identify(&mut Cursor::new(&plain), region) else {
        return false;
    };
    let Ok(mut device) = super::super::encrypting::EncryptingDevice::new(
        Box::new(memory),
        header.payload(),
        decryption,
    ) else {
        return false;
    };
    let Ok(len) = device.seek(SeekFrom::End(0)) else {
        return false;
    };
    if device.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let device: Box<dyn VolumeDevice> = Box::new(device);
    let limits = ScanLimits {
        max_entries: 1000,
        max_depth: 16,
    };
    let cancel = CancelToken::default();
    let Ok(mut writer) = driver.open_writer(device, len, limits, &cancel) else {
        return false;
    };
    let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let data = vec![0x5A; 3000];
    writer.create_dir("New folder", now).is_ok()
        && writer
            .write_file(
                "New folder/data.bin",
                &mut data.as_slice(),
                Some(3000),
                FileWrite {
                    now,
                    overwrite: false,
                },
                &cancel,
            )
            .is_ok()
        && writer.sync().is_ok()
}

#[test]
fn undamaged_volumes_take_the_change_of_the_corruption_tests() {
    for (name, _) in WRITABLE_FIXTURES {
        assert!(try_writing(&fixture(name)), "{name}");
    }
    // Not those whose conversion is not complete, nor suspended ones.
    for name in ["bitlocker-xts256-partial.img", CLEAR_FIXTURE] {
        assert!(!try_writing(&fixture(name)), "{name}");
    }
}

fn writable_fixtures() -> &'static [Vec<u8>] {
    static BYTES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    BYTES.get_or_init(|| {
        WRITABLE_FIXTURES
            .iter()
            .map(|(name, _)| fixture(name))
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Damaged volumes (the header sector, the metadata blocks, believed or
    /// not, the encrypted sectors of the FAT volume and its moved first
    /// sectors, a cut image) unlocked and written never panic, and never
    /// write the header or the metadata areas.
    #[test]
    fn damaged_volumes_are_contained_when_written(
        index in 0..WRITABLE_FIXTURES.len(),
        header in proptest::collection::vec((0..512_usize, any::<u8>()), 0..3),
        metadata in proptest::collection::vec((0..1024_usize, any::<u8>()), 0..4),
        believed in any::<bool>(),
        sectors in proptest::collection::vec((0..FAT_SIZE + 8192, any::<u8>()), 0..12),
        cut in proptest::option::of(0..245_760_usize),
    ) {
        let mut bytes = writable_fixtures()[index].clone();
        for (at, byte) in header {
            bytes[at] = byte;
        }
        if let Some(Layout::Windows7 { .. } | Layout::ToGo) = Layout::of(&bytes[..512]) {
            let offsets = blocks(&bytes);
            if offsets.iter().all(|offset| offset + METADATA_AREA as usize <= bytes.len()) {
                for block in offsets {
                    for (at, byte) in &metadata {
                        bytes[block + at] = *byte;
                    }
                }
                if believed {
                    let in_range = offsets.iter().all(|offset| {
                        usize::from(le16(&bytes, offset + 8)) * 16 + 8 + offset < bytes.len()
                    });
                    if in_range {
                        fix_checksums(&mut bytes);
                    }
                }
            }
        }
        // The FAT volume's sectors, and the moved first sectors after it.
        for (at, byte) in sectors {
            bytes[512 * 16 + at % (FAT_SIZE + 8192 - 512 * 16)] = byte;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.max(512));
        }
        let _ = try_writing(&bytes);
    }
}

#[test]
fn first_sectors_said_to_be_moved_into_metadata_are_not_written() {
    // Found by damaged_volumes_are_contained_when_written: a volume whose
    // (believed) metadata says its first sectors were moved into the second
    // metadata area would have them written there.
    let mut bytes = fixture("bitlocker-xts128.img");
    let [_, second, _] = blocks(&bytes);
    for block in blocks(&bytes) {
        let moved = entries_at(&bytes, block, 0xF, 0xF);
        assert_eq!(moved.len(), 1);
        bytes[moved[0] + 8..moved[0] + 16].copy_from_slice(&(second as u64).to_le_bytes());
    }
    fix_checksums(&mut bytes);
    let header = open_bytes(&bytes).unwrap();
    assert_eq!(header.moved.offset, second as u64);
    let cipher = by_vmk(&bytes).cipher;
    for (offset, len) in [(0, 512), (8000, 400), (0, 8192)] {
        assert_eq!(
            cipher.range_refusal(offset, len),
            Some(METADATA_WRITE_MESSAGE),
            "{offset} {len}"
        );
    }
    // The rest of the FAT volume is still written.
    assert_eq!(cipher.range_refusal(8192, 512), None);
    // A change (the boot sector read from the metadata does not look like
    // FAT) writes nothing into the metadata.
    assert!(!try_writing(&bytes));
}

/// The record Windows Server 2025 appended to the volume header block entry
/// of a finished `BitLocker` volume (AES-CBC 128, exFAT, MBR; `manage-bde`):
/// type 5, 76 bytes, the conversion flags 0x0A at 8.
const WINDOWS_RECORD: [u8; 76] = [
    0x05, 0x00, 0x4C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00,
    0x00, 0x02, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF4, 0x65, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x01, 0x03, 0x02, 0x00, 0x20, 0x20, 0x02,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// `bytes` with `record` appended to the volume header block entry of its
/// three metadata blocks, as Windows 8 and later write it; the blocks'
/// sizes and CRC-32 validations redone (the size field rounded up to 16
/// bytes, as Windows does).
fn with_record(bytes: &[u8], record: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for block in blocks(bytes) {
        let end = block + 64 + le32(bytes, block + 64) as usize;
        let at = entries_at(bytes, block, 0xF, 0xF)[0];
        let len = usize::from(le16(bytes, at));
        let mut body = bytes[block + 112..at + len].to_vec();
        body.extend_from_slice(record);
        let grown = u16::try_from(len + record.len()).unwrap();
        let entry = at - block - 112;
        body[entry..entry + 2].copy_from_slice(&grown.to_le_bytes());
        body.extend_from_slice(&bytes[at + len..end]);
        let size = u32::try_from(48 + body.len()).unwrap();
        let checked = (64 + 48 + body.len()).div_ceil(16) * 16;
        out[block + 8..block + 10]
            .copy_from_slice(&u16::try_from(checked / 16).unwrap().to_le_bytes());
        out[block + 64..block + 68].copy_from_slice(&size.to_le_bytes());
        out[block + 76..block + 80].copy_from_slice(&size.to_le_bytes());
        out[block + 112..block + 112 + body.len()].copy_from_slice(&body);
        out[block + 112 + body.len()..block + checked + 64].fill(0);
        out[block + checked..block + checked + 4].copy_from_slice(&[8, 0, 2, 0]);
    }
    fix_checksums(&mut out);
    out
}

/// `bytes` whose blocks carry Windows' conversion record with `flags`.
fn with_flags(bytes: &[u8], flags: u32) -> Vec<u8> {
    let mut record = WINDOWS_RECORD;
    record[8..12].copy_from_slice(&flags.to_le_bytes());
    with_record(bytes, &record)
}

fn conversion_fact(bytes: &[u8]) -> Option<String> {
    let mut reader = Cursor::new(bytes);
    let mut probe = VolumeProbe::new(&bytes[..4096], bytes.len() as u64, &mut reader);
    facts(&mut probe)
        .unwrap()
        .into_iter()
        .find(|fact| fact.label == "Conversion")
        .map(|fact| fact.value)
}

/// Windows 8 and later keep the FVE states "encrypted" while a conversion
/// is paused or the volume is being decrypted, and say so in the flags of a
/// record they append to the volume header block entry (volumes
/// Windows Server 2025 made were writable while their encryption was paused,
/// so a resumed conversion would have encrypted lcmd's encrypted sectors
/// again).
#[test]
fn windows_conversion_records_say_whether_the_conversion_is_complete() {
    let original = fixture("bitlocker-xts128.img");
    // Finished, whole volume or used space only: written.
    for flags in [0x0A, 0x0B] {
        let bytes = with_flags(&original, flags);
        let header = open_bytes(&bytes).unwrap();
        assert_eq!(header.flags, flags);
        assert_eq!(header.moved, open_bytes(&original).unwrap().moved);
        let decryption = by_vmk(&bytes);
        assert_eq!(decryption.cipher.write_refusal(), None, "0x{flags:X}");
        assert_eq!(conversion_fact(&bytes), None);
        assert_eq!(
            decrypted(&bytes, decryption),
            decrypted(&original, by_vmk(&original))
        );
    }
    // Encryption paused: opens, read-only with the reason.
    let paused = with_flags(&original, 0x4A);
    let decryption = by_vmk(&paused);
    assert_eq!(
        decryption.cipher.write_refusal(),
        Some(PAUSED_WRITE_MESSAGE)
    );
    assert_eq!(
        decrypted(&paused, decryption),
        decrypted(&original, by_vmk(&original))
    );
    assert_eq!(
        conversion_fact(&paused).as_deref(),
        Some("paused (flags 0x4A)")
    );
    // Being decrypted (paused or not): refused before any password, since
    // which sectors are plain already is not in the metadata.
    for flags in [0x14A, 0x10A] {
        let bytes = with_flags(&original, flags);
        let refused = refusal(open_bytes(&bytes).unwrap_err());
        assert_eq!(refused.category, Category::Encrypted);
        assert_eq!(refused.message, DECRYPTING_MESSAGE);
        assert_eq!(
            refused.items,
            vec![Item::new("conversion flags", format!("0x{flags:X}"))]
        );
        assert_eq!(
            conversion_fact(&bytes),
            Some(format!("decrypting (flags 0x{flags:X})"))
        );
    }
    // Records that are not Windows' conversion record, or do not fit the
    // entry, are ignored.
    let mut other = WINDOWS_RECORD;
    other[0] = 6;
    other[8] = 0x4A;
    let mut too_long = WINDOWS_RECORD;
    too_long[2] = 77;
    too_long[8] = 0x4A;
    let mut too_short = WINDOWS_RECORD;
    too_short[2] = 11;
    too_short[8] = 0x4A;
    for record in [
        &other[..],
        &too_long[..],
        &too_short[..],
        &WINDOWS_RECORD[..11],
    ] {
        let bytes = with_record(&original, record);
        assert_eq!(open_bytes(&bytes).unwrap().flags, 0, "{record:02X?}");
    }
    assert_eq!(conversion_flags(&[]), 0);
    assert_eq!(conversion_flags(&[0; 16]), 0);
}

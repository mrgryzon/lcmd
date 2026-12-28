//! VDI images encrypted by `VirtualBox` (Settings → General → Disk
//! Encryption, `VBoxManage encryptmedium`), writable once unlocked: the key
//! store in the
//! machine's `.vbox` file and the container unlock hook
//! ([`LockedImage`], [`Disk::locked`]).
//!
//! # The format
//!
//! Taken from the `VirtualBox` sources (<https://www.virtualbox.org/svn/vbox/trunk>):
//!
//! - `src/VBox/Storage/VDFilterCrypt.cpp`: the encryption is a VD filter
//!   ("CRYPT"), not part of the VDI: its header has no flag or image type for
//!   it (`VDICore.h`). The ciphers are `AES-XTS128-PLAIN64` (a 32-byte key)
//!   and `AES-XTS256-PLAIN64` (64 bytes; the XOR "cipher" is for testing
//!   only and has no key store). Every data unit is encrypted with the IV
//!   `plain64`: the unit's number, little-endian, in the first 8 of 16 bytes;
//!   the number is the offset of the virtual disk divided by the unit size,
//!   512 bytes for VDI (the block size of its region,
//!   `vdIOIntIoCtxGetDataUnitSize` in `VD.cpp`). So: [`IvNumbers::Logical`],
//!   512-byte sectors.
//! - `src/VBox/Storage/VDKeyStore.cpp`: the key store, base64 of a packed
//!   little-endian `VDKeyStore` of 250 bytes: magic `0x454e4353` ("SCNE"),
//!   version `0x0100`, the cipher name and the key derivation name
//!   (`PBKDF2-SHA1`, `PBKDF2-SHA256`, `PBKDF2-SHA512`; `VirtualBox` writes
//!   SHA-256) in 32 bytes each, the key size, the DEK digest (32 bytes) and
//!   its size, the digest's salt (32 bytes) and iterations, the DEK's salt (32
//!   bytes) and iterations, the size of the encrypted DEK and the encrypted
//!   DEK (64 bytes). Unlocking (`vdKeyStoreGetDekFromEncoded`): the key is
//!   PBKDF2(password up to its NUL, DEK salt, DEK iterations, key size); the
//!   DEK is the encrypted DEK decrypted with the store's cipher under that key
//!   and an all-zero IV (one XTS data unit); the password is right when
//!   PBKDF2(DEK, digest salt, digest iterations, digest size) equals the
//!   stored digest (compared over the hash's size) — wrong passwords are
//!   told reliably.
//! - `src/VBox/Main/src-server/MediumImpl.cpp` and `src/VBox/Main/xml/Settings.cpp`:
//!   the key store is the medium property `CRYPT/KeyStore` of the base medium
//!   (`CRYPT/KeyId` names the password), saved as `<Property name=…
//!   value=…/>` children of its `<HardDisk uuid="{…}">` element in the
//!   machine's media registry; differencing images (snapshots) are
//!   `<HardDisk>` children of their parent and use the base's key store.
//!   `RTBase64Encode` (`src/VBox/Runtime/common/string/base64.cpp`) breaks
//!   the base64 after 64 characters with the host's end of line, so the
//!   attribute holds `&#10;` or `&#13;&#10;`.
//! - `VDPrepareWithFilters` in `VD.cpp` (`encryptmedium`) encrypts the
//!   allocated blocks in place: unallocated blocks stay unallocated. They read
//!   as zeros here (as before the image was encrypted; `VirtualBox` itself
//!   passes the zeros through the filter, so the guest sees noise there).
//!
//! The image's UUID (`uuidCreate` of the VDI header, in the mixed-endian
//! layout `RTUuidToStr` prints) is looked up in the `.vbox` files next to the
//! image and in its parent folder (`VM/VM.vbox` with `VM/VM.vdi` or
//! `VM/Disks/VM.vdi`): at most [`MAX_MACHINE_FILES`] files of at most
//! [`MAX_MACHINE_FILE_BYTES`] each per folder, read with a small XML reader
//! that keeps only what it needs ([`parse_machine_file`]). A file in the
//! image's folder that registers the image decides; the parent folder is
//! asked only when none does. Without a machine file (an image copied alone,
//! or inside an archive) an encrypted VDI opens like any other (and shows no
//! partition table): the image itself does not say that it is encrypted, so
//! it is read-only unless its content shows it is not (the rule is in
//! `vdi.rs`; [`MachineFile`] tells the three cases apart).
//! A registration with `CRYPT/` properties but no key store is refused
//! ([`KEY_STORE_MISSING_MESSAGE`]). A snapshot (a differencing image,
//! registered as a `<HardDisk>` child of its parent) has no key store of its
//! own: it uses its base's, and its lock digests the key store only, so the
//! images of a chain share one key (`parent::ChainKeys`). The same machine
//! files say where the parent of a snapshot is ([`locations`]).
//!
//! Key stores and machine files are hostile input: sizes are checked before
//! use, the key derivation is bounded ([`KdfLimits`]) and cancellable, and
//! nothing panics. `Debug` shows names and counts only.
use std::fmt;

use base64::Engine;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::i18n::gettext;
use crate::n_;
use crate::vfs::{CancelToken, ReadSeek};

use super::DiskError;
use super::container::Siblings;
use super::crypt::cipher::{Iv, Mode, UNSUPPORTED_CIPHER};
use super::crypt::kdf::{UNSUPPORTED_KDF, pbkdf2};
use super::crypt::{
    CipherSpec, Decryption, Hash, IvNumbers, Kdf, KdfLimits, LockedImage, UnlockError,
};
use super::device::Disk;
use super::diagnosis::{Category, Fact, Item, Refusal};
use super::partition::guid_text;

/// Bytes of a decoded key store (`VDKeyStore`).
pub const KEY_STORE_BYTES: usize = 250;
/// `VD_KEYSTORE_MAGIC` ("SCNE" little-endian).
const MAGIC: u32 = 0x454E_4353;
/// `VD_KEYSTORE_VERSION`.
const VERSION: u16 = 0x0100;
/// Most characters of an encoded key store (336 of base64 and line breaks).
const MAX_KEY_STORE_TEXT: usize = 4096;
/// Most `.vbox` files read per folder.
pub const MAX_MACHINE_FILES: usize = 8;
/// Largest `.vbox` file read.
pub const MAX_MACHINE_FILE_BYTES: u64 = 4 << 20;
/// Deepest element nesting of a machine file.
const MAX_DEPTH: usize = 64;
/// Most `<HardDisk>` elements of a machine file.
const MAX_HARD_DISKS: usize = 4096;
/// Most `CRYPT/` properties kept per hard disk.
const MAX_PROPERTIES: usize = 16;
/// Where the image's UUID (`uuidCreate`) lies in the VDI header.
const UUID_AT: usize = 0x188;
/// Longest `location` of a `<HardDisk>` kept, in bytes.
const MAX_LOCATION: usize = 4096;
/// Most parent locations taken from machine files.
const MAX_LOCATIONS: usize = 8;

/// Refused: a key store that cannot be decoded or holds impossible sizes.
pub const KEY_STORE_MESSAGE: &str =
    n_!("the key store of this VirtualBox encrypted disk image is damaged");
/// Refused: a key store of another version.
pub const KEY_STORE_VERSION_MESSAGE: &str =
    n_!("the key store of this VirtualBox encrypted disk image has an unsupported version");
/// Refused: the machine file says the image is encrypted but has no key store.
pub const KEY_STORE_MISSING_MESSAGE: &str =
    n_!("VirtualBox encrypted disk image? The key store in the machine's .vbox file was not found");

/// The two ciphers of the "CRYPT" filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum XtsCipher {
    Aes128,
    Aes256,
}

impl XtsCipher {
    /// The cipher named `name` (a NUL-terminated field of 32 bytes).
    fn parse(name: &[u8]) -> Option<Self> {
        match c_string(name) {
            b"AES-XTS128-PLAIN64" => Some(Self::Aes128),
            b"AES-XTS256-PLAIN64" => Some(Self::Aes256),
            _ => None,
        }
    }

    /// The size of its key (both XTS keys).
    fn key_bytes(self) -> usize {
        match self {
            Self::Aes128 => 32,
            Self::Aes256 => 64,
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Aes128 => "AES-XTS-128",
            Self::Aes256 => "AES-XTS-256",
        }
    }

    fn note(self) -> &'static str {
        match self {
            Self::Aes128 => n_!("Encrypted (AES-XTS-128)"),
            Self::Aes256 => n_!("Encrypted (AES-XTS-256)"),
        }
    }

    fn spec() -> CipherSpec {
        CipherSpec {
            mode: Mode::Xts,
            iv: Iv::Plain64,
        }
    }
}

/// The bytes of a NUL-terminated string field (all of it without a NUL).
fn c_string(field: &[u8]) -> &[u8] {
    field
        .iter()
        .position(|byte| *byte == 0)
        .map_or(field, |end| &field[..end])
}

/// A string field (or other hostile text) for display: printable, short.
fn printable(field: &[u8], max: usize) -> String {
    String::from_utf8_lossy(field)
        .chars()
        .filter(|ch| !ch.is_control())
        .take(max)
        .collect()
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..at + 4)
        .and_then(|field| field.try_into().ok())
        .map_or(0, u32::from_le_bytes)
}

fn field32(bytes: &[u8], at: usize) -> [u8; 32] {
    bytes
        .get(at..at + 32)
        .and_then(|field| field.try_into().ok())
        .unwrap_or([0; 32])
}

/// A checked key store.
#[derive(Clone, PartialEq, Eq)]
struct KeyStore {
    cipher: XtsCipher,
    hash: Hash,
    dek_salt: [u8; 32],
    dek_iterations: u32,
    digest: [u8; 32],
    /// The bytes of PBKDF2 output in the digest (at most the hash's size).
    digest_len: usize,
    digest_salt: [u8; 32],
    digest_iterations: u32,
    /// The encrypted DEK (the key size).
    encrypted_dek: Vec<u8>,
}

impl fmt::Debug for KeyStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeyStore")
            .field("cipher", &self.cipher)
            .field("hash", &self.hash)
            .field("dek_iterations", &self.dek_iterations)
            .field("digest_iterations", &self.digest_iterations)
            .finish_non_exhaustive()
    }
}

/// The 250 bytes of the base64 key store `text` (line breaks and other white
/// space ignored, as `RTBase64Decode` does).
fn decode_key_store(text: &str) -> Option<Vec<u8>> {
    if text.len() > MAX_KEY_STORE_TEXT {
        return None;
    }
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    let raw = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()?;
    (raw.len() == KEY_STORE_BYTES).then_some(raw)
}

/// A refusal of an encrypted image, with the key store's facts.
fn refusal(message: &'static str, items: Vec<Item>, facts: &[Fact]) -> DiskError {
    Refusal {
        category: Category::Encrypted,
        message: gettext(message),
        items,
        facts: facts.to_vec(),
    }
    .into()
}

/// `error` (a refusal from the crypt module) with `facts` added.
fn with_facts(error: DiskError, facts: &[Fact]) -> DiskError {
    match error {
        DiskError::Refused(mut refused) => {
            refused.facts.extend(facts.iter().cloned());
            DiskError::Refused(refused)
        }
        other => other,
    }
}

impl KeyStore {
    /// Checks the decoded key store `raw` (250 bytes).
    fn parse(raw: &[u8], facts: &[Fact]) -> Result<Self, DiskError> {
        let magic = le32(raw, 0);
        let version = raw
            .get(4..6)
            .map_or(0, |field| u16::from_le_bytes([field[0], field[1]]));
        if magic != MAGIC || version != VERSION {
            return Err(refusal(
                KEY_STORE_VERSION_MESSAGE,
                vec![
                    Item::new("u32Magic", format!("0x{magic:08X}")),
                    Item::new("u16Version", format!("0x{version:04X}")),
                ],
                facts,
            ));
        }
        let cipher_field = raw.get(6..38).unwrap_or_default();
        let Some(cipher) = XtsCipher::parse(cipher_field) else {
            return Err(refusal(
                UNSUPPORTED_CIPHER,
                vec![Item::new("szCipher", printable(c_string(cipher_field), 32))],
                facts,
            ));
        };
        let kdf_field = raw.get(38..70).unwrap_or_default();
        let hash = match c_string(kdf_field) {
            b"PBKDF2-SHA1" => Hash::Sha1,
            b"PBKDF2-SHA256" => Hash::Sha256,
            // PBKDF2-SHA512: VirtualBox itself compares 64 digest bytes with
            // a 32-byte field (it never writes such a key store).
            _ => {
                return Err(refusal(
                    UNSUPPORTED_KDF,
                    vec![Item::new("szKeyDeriv", printable(c_string(kdf_field), 32))],
                    facts,
                ));
            }
        };
        let key_bytes = le32(raw, 70);
        let digest_len = le32(raw, 106);
        let encrypted_len = le32(raw, 182);
        let damaged = |name: &str, value: u32| {
            refusal(
                KEY_STORE_MESSAGE,
                vec![Item::new(name, value.to_string())],
                facts,
            )
        };
        if usize::try_from(key_bytes).ok() != Some(cipher.key_bytes()) {
            return Err(damaged("cbKey", key_bytes));
        }
        if digest_len == 0 || digest_len as usize > hash.size() {
            return Err(damaged("cbDekDigest", digest_len));
        }
        // XTS turns the DEK into as many bytes.
        if encrypted_len != key_bytes {
            return Err(damaged("cbDekEnc", encrypted_len));
        }
        let store = Self {
            cipher,
            hash,
            digest: field32(raw, 74),
            digest_len: digest_len as usize,
            digest_salt: field32(raw, 110),
            digest_iterations: le32(raw, 142),
            dek_salt: field32(raw, 146),
            dek_iterations: le32(raw, 178),
            encrypted_dek: raw
                .get(186..186 + cipher.key_bytes())
                .unwrap_or_default()
                .to_vec(),
        };
        for (name, iterations) in [
            ("cDekIterations", store.dek_iterations),
            ("cDekDigestIterations", store.digest_iterations),
        ] {
            if iterations == 0 {
                return Err(damaged(name, 0));
            }
            Kdf::Pbkdf2 {
                hash,
                iterations,
                salt: Vec::new(),
            }
            .check(&KdfLimits::default())
            .map_err(|error| with_facts(error, facts))?;
        }
        Ok(store)
    }

    /// The DEK if `password` opens the key store.
    fn unlock(
        &self,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Zeroizing<Vec<u8>>, UnlockError> {
        let mut key = Zeroizing::new(vec![0; self.cipher.key_bytes()]);
        pbkdf2(
            self.hash,
            password,
            &self.dek_salt,
            self.dek_iterations,
            &mut key,
            cancel,
        )?;
        let mut dek = Zeroizing::new(self.encrypted_dek.clone());
        // One XTS data unit with an all-zero IV.
        XtsCipher::spec().cipher(&key)?.decrypt(0, &mut dek);
        // As VirtualBox: PBKDF2 output of the stored size, compared over the
        // hash's size (zeros past the output).
        let mut check = Zeroizing::new(vec![0; self.hash.size()]);
        pbkdf2(
            self.hash,
            &dek,
            &self.digest_salt,
            self.digest_iterations,
            &mut check[..self.digest_len],
            cancel,
        )?;
        if check[..] == self.digest[..self.hash.size()] {
            Ok(dek)
        } else {
            Err(UnlockError::WrongPassword)
        }
    }
}

/// The encryption of a VDI image: its key store, from the machine file.
pub(super) struct VdiLock {
    store: KeyStore,
    facts: Vec<Fact>,
    digest: [u8; 32],
}

impl fmt::Debug for VdiLock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VdiLock")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl LockedImage for VdiLock {
    fn name(&self) -> &'static str {
        self.store.cipher.short()
    }

    fn header_digest(&self) -> [u8; 32] {
        self.digest
    }

    fn iv_numbers(&self) -> IvNumbers {
        IvNumbers::Logical
    }

    fn facts(&self) -> Vec<Fact> {
        self.facts.clone()
    }

    fn note(&self) -> Option<&'static str> {
        Some(self.store.cipher.note())
    }

    fn unlock(
        &self,
        _disk: &Disk,
        _image: &mut dyn ReadSeek,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Decryption, UnlockError> {
        if cancel.is_cancelled() {
            return Err(DiskError::Cancelled.into());
        }
        // VirtualBox passes the password as a C string (`strlen`).
        let password = password.split(|byte| *byte == 0).next().unwrap_or_default();
        let dek = self.store.unlock(password, cancel)?;
        Ok(Decryption {
            cipher: XtsCipher::spec().cipher(&dek)?,
            sector_size: 512,
            iv_unit: 512,
            iv_offset: 0,
        })
    }
}

/// What a machine file says about an image.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Registration {
    /// The machine file, relative to the image's folder (`VM.vbox`,
    /// `../VM.vbox`).
    file: String,
    /// The `CRYPT/` properties of the image's base medium.
    properties: Vec<(String, String)>,
}

impl Registration {
    fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// What the machine files next to a VDI image say about its encryption.
#[derive(Debug)]
pub(super) enum MachineFile {
    /// None registers the image (or it has no folder, or no UUID): it may
    /// be encrypted (the image itself does not say).
    Silent,
    /// One registers it (or its base medium) without `CRYPT/` properties:
    /// not encrypted.
    Plain,
    /// One registers it with its key store: encrypted, locked.
    Encrypted(VdiLock),
}

/// What the machine files next to the VDI image whose header is `header`
/// (or in its parent folder) say about its encryption: its lock when they
/// hold its key store.
pub(super) fn lock(siblings: Option<&Siblings>, header: &[u8]) -> Result<MachineFile, DiskError> {
    let Some(siblings) = siblings else {
        return Ok(MachineFile::Silent);
    };
    let Some(uuid) = header
        .get(UUID_AT..UUID_AT + 16)
        .and_then(|field| <[u8; 16]>::try_from(field).ok())
    else {
        return Ok(MachineFile::Silent);
    };
    if uuid == [0; 16] {
        return Ok(MachineFile::Silent);
    }
    let Some(registration) = find(siblings, &guid_text(&uuid)) else {
        return Ok(MachineFile::Silent);
    };
    let mut facts = vec![
        Fact::new(n_!("Encryption"), "VirtualBox (CRYPT filter)"),
        Fact::new(n_!("Key store"), registration.file.clone()),
    ];
    if let Some(id) = registration.property("CRYPT/KeyId") {
        facts.push(Fact::new(n_!("Key ID"), printable(id.as_bytes(), 64)));
    }
    let Some(text) = registration.property("CRYPT/KeyStore") else {
        if registration.properties.is_empty() {
            return Ok(MachineFile::Plain);
        }
        return Err(refusal(
            KEY_STORE_MISSING_MESSAGE,
            vec![Item::new("CRYPT/KeyStore", "missing")],
            &facts,
        ));
    };
    let Some(raw) = decode_key_store(text) else {
        return Err(refusal(
            KEY_STORE_MESSAGE,
            vec![Item::new("CRYPT/KeyStore", "not 250 bytes of base64")],
            &facts,
        ));
    };
    facts.extend(raw_facts(&raw));
    let store = KeyStore::parse(&raw, &facts)?;
    // The key store only (not the image's UUID): the snapshots of an
    // encrypted image use its base's key store and share its key
    // (`parent::ChainKeys`).
    let mut hasher = Sha256::new();
    hasher.update(b"vdi-keystore");
    hasher.update(&raw);
    Ok(MachineFile::Encrypted(VdiLock {
        store,
        facts,
        digest: hasher.finalize().into(),
    }))
}

/// What the key store says, as far as it can be read.
fn raw_facts(raw: &[u8]) -> Vec<Fact> {
    if le32(raw, 0) != MAGIC {
        return Vec::new();
    }
    let field =
        |range: std::ops::Range<usize>| printable(c_string(raw.get(range).unwrap_or_default()), 32);
    let version = raw
        .get(4..6)
        .map_or(0, |field| u16::from_le_bytes([field[0], field[1]]));
    vec![
        Fact::new(
            n_!("Version"),
            format!("{}.{}", version >> 8, version & 0xFF),
        ),
        Fact::new(n_!("Cipher"), field(6..38)),
        Fact::new(
            n_!("Key derivation"),
            format!("{}, {} rounds", field(38..70), le32(raw, 178)),
        ),
    ]
}

/// The registration of the image with the UUID `uuid` (as `guid_text`
/// writes it) in the machine files of the image's folder, else of its
/// parent folder: one with a key store first.
fn find(siblings: &Siblings, uuid: &str) -> Option<Registration> {
    for (folder, prefix) in [(Some(siblings.clone()), ""), (siblings.parent(), "../")] {
        let Some(folder) = folder else { continue };
        let Ok(names) = folder.names_ending_with(".vbox", MAX_MACHINE_FILES) else {
            continue;
        };
        let mut first = None;
        for name in names {
            let Ok(Some(bytes)) = folder.read_small(&name, MAX_MACHINE_FILE_BYTES) else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let Some(disks) = parse_machine_file(text) else {
                continue;
            };
            let Some(disk) = registered(&disks, uuid) else {
                continue;
            };
            let found = Registration {
                file: format!("{prefix}{name}"),
                properties: disk.properties.clone(),
            };
            if found.property("CRYPT/KeyStore").is_some() {
                return Some(found);
            }
            first.get_or_insert(found);
        }
        if first.is_some() {
            return first;
        }
    }
    None
}

/// Where the machine files next to an image (or in the folder above) say the
/// image with the UUID `uuid` (as `guid_text` writes it) is: the
/// `location`s of its `<HardDisk>` elements (`VirtualBox` keeps the parents
/// of snapshots there, `VM/VM.vbox` with `VM/VM.vdi` and
/// `VM/Snapshots/{…}.vdi`), as paths relative to the image's folder (a
/// relative location is relative to the machine folder) or absolute, in the
/// order found; at most [`MAX_LOCATIONS`]. A machine file in the image's own
/// folder that registers it decides. The paths are hostile: `parent.rs`
/// checks them and the identity of the file they lead to.
pub(super) fn locations(siblings: Option<&Siblings>, uuid: &str) -> Vec<String> {
    let Some(siblings) = siblings else {
        return Vec::new();
    };
    for (folder, prefix) in [(Some(siblings.clone()), ""), (siblings.parent(), "../")] {
        let Some(folder) = folder else { continue };
        let Ok(names) = folder.names_ending_with(".vbox", MAX_MACHINE_FILES) else {
            continue;
        };
        let mut found: Vec<String> = Vec::new();
        for name in names {
            let Ok(Some(bytes)) = folder.read_small(&name, MAX_MACHINE_FILE_BYTES) else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let Some(disks) = parse_machine_file(text) else {
                continue;
            };
            for disk in disks.iter().filter(|disk| same_uuid(&disk.uuid, uuid)) {
                let location = disk.location.trim();
                if location.is_empty() || location.contains('\0') {
                    continue;
                }
                let path = if is_absolute(location) {
                    location.to_owned()
                } else {
                    format!("{prefix}{location}")
                };
                if found.len() < MAX_LOCATIONS && !found.contains(&path) {
                    found.push(path);
                }
            }
        }
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Whether the `location` of a machine file is absolute (`/…`, `\\…`,
/// `C:\…`, `C:/…`).
fn is_absolute(location: &str) -> bool {
    let bytes = location.as_bytes();
    location.starts_with(['/', '\\'])
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// A `<HardDisk>` element of a machine file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct HardDisk {
    /// Its `uuid` attribute as written (`{…}`).
    pub uuid: String,
    /// Its `location` attribute: the image file, relative to the machine
    /// folder or absolute (at most [`MAX_LOCATION`] bytes; else empty).
    pub location: String,
    /// The `<HardDisk>` it is a child of (a differencing image's parent).
    pub parent: Option<usize>,
    /// Its `CRYPT/` properties (at most [`MAX_PROPERTIES`]).
    pub properties: Vec<(String, String)>,
}

/// Whether the `uuid` attribute `attribute` names the UUID `uuid` (as
/// `guid_text` writes it; case and braces ignored).
fn same_uuid(attribute: &str, uuid: &str) -> bool {
    attribute
        .trim()
        .trim_matches(['{', '}'])
        .eq_ignore_ascii_case(uuid.trim_matches(['{', '}']))
}

/// The base medium of the hard disk with the UUID `uuid` (case and braces
/// ignored) among `disks`: the one that holds the properties.
fn registered<'a>(disks: &'a [HardDisk], uuid: &str) -> Option<&'a HardDisk> {
    let mut index = disks.iter().position(|disk| same_uuid(&disk.uuid, uuid))?;
    // Parents come before their children: this ends.
    while let Some(parent) = disks.get(index)?.parent {
        if parent >= index {
            return None;
        }
        index = parent;
    }
    disks.get(index)
}

/// The `<HardDisk>` elements of the machine file `text` (XML, hostile), with
/// their `CRYPT/` `<Property>` children; `None` when it is not well-formed
/// enough to tell (unbalanced elements, a document type with an internal
/// subset, unknown entities) or exceeds the bounds. Element names are
/// compared without a namespace prefix.
pub(super) fn parse_machine_file(text: &str) -> Option<Vec<HardDisk>> {
    let mut at = 0;
    let mut stack: Vec<(&str, Option<usize>)> = Vec::new();
    let mut disks: Vec<HardDisk> = Vec::new();
    while let Some(offset) = text.get(at..)?.find('<') {
        let start = at + offset + 1;
        let rest = text.get(start..)?;
        if let Some(comment) = rest.strip_prefix("!--") {
            at = start + 3 + comment.find("-->")? + 3;
            continue;
        }
        if rest.starts_with("![CDATA[") {
            at = start + rest.find("]]>")? + 3;
            continue;
        }
        if rest.starts_with('?') {
            at = start + rest.find("?>")? + 2;
            continue;
        }
        if rest.starts_with('!') {
            let end = rest.find('>')?;
            if rest[..end].contains('[') {
                return None;
            }
            at = start + end + 1;
            continue;
        }
        if let Some(close) = rest.strip_prefix('/') {
            let end = close.find('>')?;
            let (open, _) = stack.pop()?;
            if open != close[..end].trim_end() {
                return None;
            }
            at = start + 1 + end + 1;
            continue;
        }
        let tag = Tag::parse(rest)?;
        at = start + tag.len;
        let parent = stack.last().and_then(|(_, disk)| *disk);
        let mut disk = None;
        match local_name(tag.name) {
            "HardDisk" => {
                if disks.len() >= MAX_HARD_DISKS {
                    return None;
                }
                disk = Some(disks.len());
                disks.push(HardDisk {
                    uuid: tag.attribute("uuid").unwrap_or_default(),
                    location: tag
                        .attribute("location")
                        .filter(|location| location.len() <= MAX_LOCATION)
                        .unwrap_or_default(),
                    parent,
                    properties: Vec::new(),
                });
            }
            "Property" => {
                if let Some(index) = parent
                    && let Some(name) = tag.attribute("name")
                    && name.starts_with("CRYPT/")
                {
                    let value = tag.attribute("value").unwrap_or_default();
                    let properties = &mut disks.get_mut(index)?.properties;
                    if properties.len() < MAX_PROPERTIES {
                        properties.push((name, value));
                    }
                }
            }
            _ => {}
        }
        if !tag.empty {
            if stack.len() >= MAX_DEPTH {
                return None;
            }
            stack.push((tag.name, disk));
        }
    }
    stack.is_empty().then_some(disks)
}

/// The element name without its namespace prefix.
fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// A start tag: its name, decoded attributes, length and whether it is
/// empty (`<…/>`).
struct Tag<'a> {
    name: &'a str,
    attributes: Vec<(&'a str, String)>,
    /// Bytes from after the `<` to after the `>`.
    len: usize,
    empty: bool,
}

impl<'a> Tag<'a> {
    /// The start tag at the start of `text` (just after its `<`).
    fn parse(text: &'a str) -> Option<Self> {
        let name_end = text.find(|ch: char| ch.is_ascii_whitespace() || ch == '>' || ch == '/')?;
        let name = &text[..name_end];
        if name.is_empty() {
            return None;
        }
        let mut attributes = Vec::new();
        let mut at = name_end;
        loop {
            let rest = text.get(at..)?;
            let trimmed = rest.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
            at += rest.len() - trimmed.len();
            if trimmed.starts_with('>') {
                return Some(Self {
                    name,
                    attributes,
                    len: at + 1,
                    empty: false,
                });
            }
            if trimmed.starts_with("/>") {
                return Some(Self {
                    name,
                    attributes,
                    len: at + 2,
                    empty: true,
                });
            }
            let key_end = trimmed.find(|ch: char| ch == '=' || ch.is_ascii_whitespace())?;
            let key = &trimmed[..key_end];
            if key.is_empty() || key.contains(['<', '>', '/', '"', '\'']) {
                return None;
            }
            let after = trimmed[key_end..].trim_start_matches(|ch: char| ch.is_ascii_whitespace());
            let after = after.strip_prefix('=')?;
            let after = after.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
            let quote = after
                .chars()
                .next()
                .filter(|ch| *ch == '"' || *ch == '\'')?;
            let value_end = after[1..].find(quote)?;
            let value = &after[1..=value_end];
            attributes.push((key, decode_entities(value)?));
            // Up to after the closing quote.
            at = text.len() - (after.len() - value_end - 2);
        }
    }

    /// The decoded attribute `name`.
    fn attribute(&self, name: &str) -> Option<String> {
        self.attributes
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    }
}

/// `raw` with its character and entity references replaced; `None` for an
/// unknown or broken one.
fn decode_entities(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semicolon = after.find(';').filter(|end| *end <= 10)?;
        let entity = &after[..semicolon];
        let ch = match entity {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    entity.strip_prefix('#')?.parse().ok()?
                };
                char::from_u32(code)?
            }
        };
        out.push(ch);
        rest = &after[semicolon + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
#[path = "vdi_crypt_tests.rs"]
mod tests;

//! LUKS1 and LUKS2 volumes (cryptsetup's on-disk format). Their headers are
//! only read; once unlocked, the payload is written through an
//! [`super::encrypting::EncryptingDevice`] (the files of FAT and exFAT
//! volumes in it can be changed).
//!
//! LUKS1: a 592-byte big-endian header with the cipher, the master key
//! digest (PBKDF2) and eight keyslots (PBKDF2 of the password, then the
//! anti-forensic split key material at their offset). LUKS2: two copies of a
//! binary header with a SHA-256 checksum, each followed by JSON metadata
//! (keyslots with PBKDF2, Argon2i or Argon2id; segments; digests); the valid
//! copy with the highest sequence number counts.
//!
//! Supported: the ciphers of [`super::cipher`] (`aes-xts-plain64`,
//! `aes-cbc-essiv:sha256`, `aes-cbc-plain64`, `…-plain`), sectors of 512 to
//! 4096 bytes, one `crypt` segment (fixed or `dynamic` size), any keyslot the
//! password opens, also when its key material is encrypted with another
//! cipher or key size than the data. Refused with a reason: other ciphers,
//! authenticated encryption (`--integrity`), OPAL self-encrypting drives
//! (`--hw-opal`), unknown mandatory requirements, detached headers (the data
//! lies elsewhere), volumes in the middle of a reencryption, keyslots above
//! the [`KdfLimits`]. Tokens (TPM2,
//! FIDO2, systemd-cryptenroll) are ignored: their volumes open with a
//! password keyslot if they have one.
use std::collections::BTreeMap;
use std::io::{self, SeekFrom};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::cipher::CipherSpec;
use super::kdf::{self, Hash, Kdf, KdfLimits};
use super::{Decryption, EncryptedVolume, LockedVolume, UnlockError, invalid_header, refused};
use crate::archive::fat::Region;
use crate::archive::vdisk::filesystem::VolumeProbe;
use crate::archive::vdisk::{DiskError, be32, be64};
use crate::n_;
use crate::vfs::{CancelToken, ReadSeek};

/// The magic of a LUKS header (and of the primary LUKS2 header).
pub const MAGIC: &[u8; 6] = b"LUKS\xba\xbe";
/// The magic of the secondary LUKS2 header.
pub const SECONDARY_MAGIC: &[u8; 6] = b"SKUL\xba\xbe";
/// The size of the LUKS1 header.
pub const LUKS1_HEADER: usize = 592;
/// The binary part of a LUKS2 header.
const BINARY_HEADER: usize = 4096;
/// A LUKS1 keyslot in use.
const KEY_ENABLED: u32 = 0x00AC_71F3;
/// LUKS1 keyslots.
const LUKS1_KEYSLOTS: usize = 8;
/// Most LUKS2 keyslots looked at (cryptsetup makes at most 32).
pub const MAX_KEYSLOTS: usize = 32;
/// Most bytes of a master key (AES-256-XTS).
pub const MAX_KEY_BYTES: usize = 64;
/// Most bytes of the key material of one keyslot (cryptsetup writes 4000
/// stripes: 256000 bytes for a 64-byte key).
pub const MAX_MATERIAL: u64 = 4 << 20;
/// Most bytes of a salt or a digest.
const MAX_SALT: usize = 1024;
/// The sizes a LUKS2 header (binary part and JSON) may have.
const LUKS2_HEADER_SIZES: [u64; 9] = [
    0x4000, 0x8000, 0x1_0000, 0x2_0000, 0x4_0000, 0x8_0000, 0x10_0000, 0x20_0000, 0x40_0000,
];

/// Refused: the header says the data lies on another device.
pub const DETACHED_MESSAGE: &str =
    n_!("this LUKS header belongs to data on another device (detached header)");
/// Refused: a reencryption has not finished.
pub const REENCRYPTION_MESSAGE: &str =
    n_!("this LUKS volume is being reencrypted; finish the reencryption with cryptsetup first");
/// Refused: no keyslot can be opened with a password.
pub const NO_KEYSLOT_MESSAGE: &str = n_!("no keyslot of this LUKS volume opens with a password");
/// Refused: the volume uses authenticated encryption (dm-integrity).
pub const INTEGRITY_MESSAGE: &str = n_!(
    "this LUKS volume uses authenticated encryption (integrity protection), which is not supported"
);
/// Refused: the drive encrypts the data itself (OPAL self-encrypting drive).
pub const OPAL_MESSAGE: &str = n_!(
    "this LUKS volume is encrypted by its drive (OPAL self-encrypting drive), which is not supported"
);
/// Refused: an unknown LUKS version or layout.
pub const UNSUPPORTED_MESSAGE: &str = n_!("this LUKS version is not supported");

/// LUKS1 and LUKS2.
pub struct Luks;

/// The LUKS version in `head`, if it starts with a LUKS header.
fn version(head: &[u8]) -> Option<u16> {
    if head.get(..6) != Some(MAGIC) {
        return None;
    }
    let raw = head.get(6..8)?;
    Some(u16::from_be_bytes([raw[0], raw[1]]))
}

impl EncryptedVolume for Luks {
    fn id(&self) -> &'static str {
        "luks"
    }

    fn recognised(&self) -> super::super::Recognised {
        super::super::Recognised::Luks
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        Ok(match version(probe.head()) {
            Some(1) => Some("LUKS1"),
            Some(2) => Some("LUKS2"),
            _ => None,
        })
    }

    fn bare_volume(&self, head: &[u8], len: u64) -> bool {
        matches!(version(head), Some(1 | 2)) && len >= LUKS1_HEADER as u64
    }

    fn open(
        &self,
        volume: &mut dyn ReadSeek,
        len: u64,
    ) -> Result<Box<dyn LockedVolume>, DiskError> {
        Ok(Box::new(open_with(volume, len, KdfLimits::default())?))
    }

    fn writes(&self) -> bool {
        true
    }
}

/// Reads and checks the LUKS header of `volume`, with the KDF bounds
/// `limits`.
fn open_with(
    volume: &mut dyn ReadSeek,
    len: u64,
    limits: KdfLimits,
) -> Result<LuksVolume, DiskError> {
    let mut head = [0; 8];
    read_at(volume, len, 0, &mut head)?;
    let mut header = match version(&head) {
        Some(1) => luks1(volume, len)?,
        Some(2) => luks2(volume, len)?,
        _ => return Err(refused(UNSUPPORTED_MESSAGE)),
    };
    header.limits = limits;
    header.check()?;
    Ok(header)
}

fn read_at(
    volume: &mut dyn ReadSeek,
    len: u64,
    offset: u64,
    buffer: &mut [u8],
) -> Result<(), DiskError> {
    if offset
        .checked_add(buffer.len() as u64)
        .is_none_or(|end| end > len)
    {
        return Err(invalid_header());
    }
    volume.seek(SeekFrom::Start(offset))?;
    volume.read_exact(buffer)?;
    Ok(())
}

/// A NUL-padded string of a LUKS1 header.
fn text(bytes: &[u8]) -> &str {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

/// One keyslot, checked.
#[derive(Clone, Debug)]
struct Keyslot {
    kdf: Kdf,
    /// Where its key material lies in the volume, and how many bytes it
    /// takes (`key_bytes * stripes`, at most [`MAX_MATERIAL`]).
    material: u64,
    material_len: u64,
    /// The cipher the key material is encrypted with, and the size of its
    /// key (derived from the password).
    cipher: CipherSpec,
    area_key_bytes: usize,
    /// The size of the master key the key material holds.
    key_bytes: usize,
    stripes: usize,
    af_hash: Hash,
}

/// The master key digest.
#[derive(Clone)]
struct MasterDigest {
    hash: Hash,
    iterations: u32,
    salt: Vec<u8>,
    digest: Vec<u8>,
}

impl std::fmt::Debug for MasterDigest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MasterDigest")
            .field("hash", &self.hash)
            .field("iterations", &self.iterations)
            .finish_non_exhaustive()
    }
}

/// A checked LUKS header.
#[derive(Clone, Debug)]
struct LuksVolume {
    keyslots: Vec<Keyslot>,
    digest: MasterDigest,
    cipher: CipherSpec,
    key_bytes: usize,
    payload: Region,
    sector_size: u32,
    iv_unit: u32,
    iv_offset: u64,
    header_digest: [u8; 32],
    limits: KdfLimits,
}

/// Checks a keyslot's layout against the volume (its key material ends by
/// `len`) and returns it. `key_bytes` is the size of the master key (the
/// key material holds `key_bytes * stripes` bytes), `area_key_bytes` the
/// size of the key derived from the password that encrypts the key material
/// with `cipher`; LUKS2 lets them differ.
#[allow(clippy::too_many_arguments)]
fn keyslot(
    kdf: Kdf,
    material: u64,
    key_bytes: usize,
    stripes: u64,
    cipher: CipherSpec,
    area_key_bytes: usize,
    af_hash: Hash,
    area_len: Option<u64>,
    len: u64,
) -> Result<Keyslot, DiskError> {
    if key_bytes == 0 || key_bytes > MAX_KEY_BYTES || stripes == 0 {
        return Err(invalid_header());
    }
    if !cipher.accepts_key(area_key_bytes) {
        return Err(refused(super::cipher::UNSUPPORTED_CIPHER));
    }
    let material_len = (key_bytes as u64)
        .checked_mul(stripes)
        .filter(|bytes| *bytes <= MAX_MATERIAL)
        .ok_or_else(invalid_header)?;
    let sectors = material_len.div_ceil(512) * 512;
    if area_len.is_some_and(|area| sectors > area)
        || material.checked_add(sectors).is_none_or(|end| end > len)
    {
        return Err(invalid_header());
    }
    Ok(Keyslot {
        kdf,
        material,
        material_len,
        cipher,
        area_key_bytes,
        key_bytes,
        stripes: usize::try_from(stripes).map_err(|_| invalid_header())?,
        af_hash,
    })
}

fn luks1(volume: &mut dyn ReadSeek, len: u64) -> Result<LuksVolume, DiskError> {
    let mut raw = [0; LUKS1_HEADER];
    read_at(volume, len, 0, &mut raw)?;
    let cipher = CipherSpec::parse_luks1(text(&raw[8..40]), text(&raw[40..72]))?;
    let hash = Hash::parse(text(&raw[72..104]))?;
    let payload = u64::from(be32(&raw, 104)) * 512;
    let key_bytes = be32(&raw, 108) as usize;
    if !cipher.accepts_key(key_bytes) {
        return Err(refused(super::cipher::UNSUPPORTED_CIPHER));
    }
    if payload < LUKS1_HEADER as u64 {
        // Data in front of the header: a detached header file.
        return Err(refused(DETACHED_MESSAGE));
    }
    if payload > len {
        return Err(invalid_header());
    }
    let digest = MasterDigest {
        hash,
        iterations: be32(&raw, 164),
        salt: raw[132..164].to_vec(),
        digest: raw[112..132].to_vec(),
    };
    let mut keyslots = Vec::new();
    for slot in 0..LUKS1_KEYSLOTS {
        let at = 208 + 48 * slot;
        if be32(&raw, at) != KEY_ENABLED {
            continue;
        }
        let kdf = Kdf::Pbkdf2 {
            hash,
            iterations: be32(&raw, at + 4),
            salt: raw[at + 8..at + 40].to_vec(),
        };
        let material = u64::from(be32(&raw, at + 40)) * 512;
        let stripes = u64::from(be32(&raw, at + 44));
        if material < LUKS1_HEADER as u64 {
            return Err(invalid_header());
        }
        // Key material ends before the payload.
        keyslots.push(keyslot(
            kdf, material, key_bytes, stripes, cipher, key_bytes, hash, None, payload,
        )?);
    }
    Ok(LuksVolume {
        keyslots,
        digest,
        cipher,
        key_bytes,
        payload: Region {
            offset: payload,
            len: len - payload,
        },
        sector_size: 512,
        iv_unit: 512,
        iv_offset: 0,
        header_digest: Sha256::digest(raw).into(),
        limits: KdfLimits::default(),
    })
}

/// A checked binary LUKS2 header with its JSON area.
struct Luks2Copy {
    seqid: u64,
    bytes: Vec<u8>,
}

/// The LUKS2 header copy at `offset` (`primary`: the first one), if valid.
fn luks2_copy(
    volume: &mut dyn ReadSeek,
    len: u64,
    offset: u64,
    primary: bool,
) -> Result<Option<Luks2Copy>, DiskError> {
    let mut binary = vec![0; BINARY_HEADER];
    if offset
        .checked_add(BINARY_HEADER as u64)
        .is_none_or(|end| end > len)
    {
        return Ok(None);
    }
    read_at(volume, len, offset, &mut binary)?;
    let magic = if primary { MAGIC } else { SECONDARY_MAGIC };
    if binary[..6] != magic[..] || binary[6..8] != [0, 2] {
        return Ok(None);
    }
    let size = be64(&binary, 8);
    if !LUKS2_HEADER_SIZES.contains(&size) || be64(&binary, 256) != offset {
        return Ok(None);
    }
    if text(&binary[72..104]) != "sha256" {
        return Ok(None);
    }
    if offset.checked_add(size).is_none_or(|end| end > len) {
        return Ok(None);
    }
    // At most 4 MiB (LUKS2_HEADER_SIZES).
    let mut bytes = vec![0; usize::try_from(size).map_err(|_| invalid_header())?];
    read_at(volume, len, offset, &mut bytes)?;
    let mut stored = [0; 32];
    stored.copy_from_slice(&bytes[448..480]);
    bytes[448..512].fill(0);
    let checksum: [u8; 32] = Sha256::digest(&bytes).into();
    if checksum != stored {
        return Ok(None);
    }
    Ok(Some(Luks2Copy {
        seqid: be64(&bytes, 16),
        bytes,
    }))
}

#[derive(Deserialize)]
struct Metadata {
    keyslots: BTreeMap<String, JsonKeyslot>,
    segments: BTreeMap<String, JsonSegment>,
    digests: BTreeMap<String, JsonDigest>,
    #[serde(default)]
    config: JsonConfig,
}

#[derive(Deserialize)]
struct JsonKeyslot {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    key_size: u32,
    af: Option<JsonAf>,
    area: Option<JsonArea>,
    kdf: Option<JsonKdf>,
    #[serde(default)]
    priority: Option<u32>,
}

#[derive(Deserialize)]
struct JsonAf {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    stripes: u64,
    #[serde(default)]
    hash: String,
}

#[derive(Deserialize)]
struct JsonArea {
    #[serde(rename = "type")]
    kind: String,
    offset: String,
    size: String,
    #[serde(default)]
    encryption: String,
    #[serde(default)]
    key_size: u32,
}

#[derive(Deserialize)]
struct JsonKdf {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    hash: String,
    #[serde(default)]
    iterations: u32,
    #[serde(default)]
    salt: String,
    #[serde(default)]
    time: u32,
    #[serde(default)]
    memory: u32,
    #[serde(default)]
    cpus: u32,
}

#[derive(Deserialize)]
struct JsonSegment {
    #[serde(rename = "type")]
    kind: String,
    offset: String,
    size: String,
    #[serde(default)]
    iv_tweak: Option<String>,
    #[serde(default)]
    encryption: String,
    #[serde(default)]
    sector_size: u32,
    #[serde(default)]
    integrity: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct JsonDigest {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    keyslots: Vec<String>,
    #[serde(default)]
    segments: Vec<String>,
    #[serde(default)]
    hash: String,
    #[serde(default)]
    iterations: u32,
    #[serde(default)]
    salt: String,
    #[serde(default)]
    digest: String,
}

#[derive(Default, Deserialize)]
struct JsonConfig {
    #[serde(default)]
    requirements: Option<JsonRequirements>,
}

#[derive(Deserialize)]
struct JsonRequirements {
    #[serde(default)]
    mandatory: Vec<String>,
}

fn number(text: &str) -> Result<u64, DiskError> {
    text.parse().map_err(|_| invalid_header())
}

fn base64(text: &str) -> Result<Vec<u8>, DiskError> {
    if text.len() > MAX_SALT * 2 {
        return Err(invalid_header());
    }
    BASE64.decode(text).map_err(|_| invalid_header())
}

/// Keys of JSON objects in numeric order.
fn by_number<T>(map: &BTreeMap<String, T>) -> Vec<(u64, &T)> {
    let mut entries: Vec<(u64, &T)> = map
        .iter()
        .filter_map(|(key, value)| Some((key.parse().ok()?, value)))
        .collect();
    entries.sort_by_key(|(key, _)| *key);
    entries
}

fn luks2(volume: &mut dyn ReadSeek, len: u64) -> Result<LuksVolume, DiskError> {
    let primary = luks2_copy(volume, len, 0, true)?;
    // The secondary copy follows the primary one; when the primary is
    // damaged, it is looked for at every offset a header size allows.
    let mut secondary = None;
    let offsets: Vec<u64> = match &primary {
        Some(primary) => vec![primary.bytes.len() as u64],
        None => LUKS2_HEADER_SIZES.to_vec(),
    };
    for offset in offsets {
        if let Some(copy) = luks2_copy(volume, len, offset, false)? {
            secondary = Some(copy);
            break;
        }
    }
    let copy = match (primary, secondary) {
        (Some(primary), Some(secondary)) if secondary.seqid > primary.seqid => secondary,
        (Some(primary), _) => primary,
        (None, Some(secondary)) => secondary,
        (None, None) => return Err(invalid_header()),
    };
    let size = copy.bytes.len() as u64;
    let json = &copy.bytes[BINARY_HEADER..];
    let end = json
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(json.len());
    let metadata: Metadata = serde_json::from_slice(&json[..end]).map_err(|_| invalid_header())?;
    let mandatory = metadata
        .config
        .requirements
        .map(|requirements| requirements.mandatory)
        .unwrap_or_default();
    // cryptsetup names `offline-reencrypt`, `online-reencrypt`,
    // `online-reencrypt-v2` and `-v3` (a reencryption in progress) and
    // `opal` (cryptsetup 2.7 `--hw-opal`: the drive encrypts, its segments
    // are `hw-opal` or `hw-opal-crypt`).
    if mandatory
        .iter()
        .any(|requirement| requirement.contains("-reencrypt"))
    {
        return Err(refused(REENCRYPTION_MESSAGE));
    }
    if mandatory.iter().any(|requirement| requirement == "opal")
        || metadata
            .segments
            .values()
            .any(|segment| segment.kind.starts_with("hw-opal"))
    {
        return Err(refused(OPAL_MESSAGE));
    }
    if !mandatory.is_empty() {
        return Err(refused(UNSUPPORTED_MESSAGE));
    }
    let Some((segment_id, segment)) = by_number(&metadata.segments)
        .into_iter()
        .find(|(_, segment)| segment.kind == "crypt")
    else {
        return Err(refused(REENCRYPTION_MESSAGE));
    };
    if metadata.segments.len() > 1 {
        return Err(refused(REENCRYPTION_MESSAGE));
    }
    if segment.integrity.is_some() {
        return Err(refused(INTEGRITY_MESSAGE));
    }
    let cipher = CipherSpec::parse(&segment.encryption)?;
    let offset = number(&segment.offset)?;
    if offset < 2 * size {
        return Err(refused(DETACHED_MESSAGE));
    }
    if offset > len {
        return Err(invalid_header());
    }
    let payload_len = if segment.size == "dynamic" {
        len - offset
    } else {
        let declared = number(&segment.size)?;
        if declared > len - offset {
            return Err(invalid_header());
        }
        declared
    };
    let sector_size = segment.sector_size;
    if !sector_size.is_power_of_two() || !(512..=super::MAX_SECTOR).contains(&sector_size) {
        return Err(invalid_header());
    }
    let iv_offset = match &segment.iv_tweak {
        Some(tweak) => number(tweak)?,
        None => 0,
    };
    // The digest that unlocks this segment, and its keyslots.
    let segment_name = segment_id.to_string();
    let Some(json_digest) = metadata
        .digests
        .values()
        .find(|digest| digest.segments.contains(&segment_name))
    else {
        return Err(invalid_header());
    };
    if json_digest.kind != "pbkdf2" {
        return Err(refused(kdf::UNSUPPORTED_KDF));
    }
    let digest = MasterDigest {
        hash: Hash::parse(&json_digest.hash)?,
        iterations: json_digest.iterations,
        salt: base64(&json_digest.salt)?,
        digest: base64(&json_digest.digest)?,
    };
    if digest.digest.is_empty() || digest.digest.len() > MAX_SALT {
        return Err(invalid_header());
    }
    let mut keyslots = Vec::new();
    let mut key_bytes = None;
    let mut slots: Vec<(u64, &JsonKeyslot)> = by_number(&metadata.keyslots)
        .into_iter()
        .filter(|(id, _)| json_digest.keyslots.contains(&id.to_string()))
        .collect();
    // Priority 2 (high) first; 0 (ignore) is never tried.
    slots.retain(|(_, slot)| slot.priority != Some(0));
    slots.sort_by_key(|(id, slot)| (slot.priority != Some(2), *id));
    for (_, slot) in slots.into_iter().take(MAX_KEYSLOTS) {
        if slot.kind != "luks2" {
            continue;
        }
        let (Some(af), Some(area), Some(json_kdf)) = (&slot.af, &slot.area, &slot.kdf) else {
            return Err(invalid_header());
        };
        if af.kind != "luks1" || area.kind != "raw" {
            return Err(refused(UNSUPPORTED_MESSAGE));
        }
        let salt = base64(&json_kdf.salt)?;
        let kdf = match json_kdf.kind.as_str() {
            "pbkdf2" => Kdf::Pbkdf2 {
                hash: Hash::parse(&json_kdf.hash)?,
                iterations: json_kdf.iterations,
                salt,
            },
            kind @ ("argon2i" | "argon2id") => Kdf::Argon2 {
                id: kind == "argon2id",
                passes: json_kdf.time,
                memory_kib: json_kdf.memory,
                lanes: json_kdf.cpus,
                salt,
            },
            _ => return Err(refused(kdf::UNSUPPORTED_KDF)),
        };
        let area_cipher = CipherSpec::parse(&area.encryption)?;
        let slot_key = slot.key_size as usize;
        if !area_cipher.accepts_key(area.key_size as usize) || !cipher.accepts_key(slot_key) {
            return Err(refused(super::cipher::UNSUPPORTED_CIPHER));
        }
        if key_bytes.is_some_and(|bytes| bytes != slot_key) {
            return Err(invalid_header());
        }
        key_bytes = Some(slot_key);
        let area_offset = number(&area.offset)?;
        let area_len = number(&area.size)?;
        // Keyslot areas lie between the headers and the data.
        if area_offset < 2 * size
            || area_offset
                .checked_add(area_len)
                .is_none_or(|end| end > offset)
        {
            return Err(invalid_header());
        }
        // The key derived from the password (it opens the area) and the
        // master key may differ in cipher and size: `cryptsetup reencrypt`
        // to a shorter key keeps the area cipher (AES-XTS with 512 bits for
        // a 256-bit AES-CBC volume key), and `--keyslot-cipher`,
        // `--keyslot-key-size` choose them freely.
        keyslots.push(keyslot(
            kdf,
            area_offset,
            slot_key,
            af.stripes,
            area_cipher,
            area.key_size as usize,
            Hash::parse(&af.hash)?,
            Some(area_len),
            offset,
        )?);
    }
    let key_bytes = key_bytes.ok_or(refused(NO_KEYSLOT_MESSAGE))?;
    Ok(LuksVolume {
        keyslots,
        digest,
        cipher,
        key_bytes,
        payload: Region {
            offset,
            len: payload_len,
        },
        sector_size,
        // dm-crypt counts IVs in 512-byte units for LUKS2 too (its "large
        // IV" sectors are an option of plain mode only).
        iv_unit: 512,
        iv_offset,
        header_digest: Sha256::digest(&copy.bytes).into(),
        limits: KdfLimits::default(),
    })
}

impl LuksVolume {
    /// Checks the costs of the digest and the keyslots against the limits:
    /// refused when the digest or every keyslot is above them.
    fn check(&self) -> Result<(), DiskError> {
        let limits = &self.limits;
        Kdf::Pbkdf2 {
            hash: self.digest.hash,
            iterations: self.digest.iterations,
            salt: Vec::new(),
        }
        .check(limits)?;
        if self.keyslots.is_empty() {
            return Err(refused(NO_KEYSLOT_MESSAGE));
        }
        let mut first_error = None;
        for slot in &self.keyslots {
            match slot.kdf.check(limits) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        Err(first_error.unwrap_or_else(invalid_header))
    }

    /// The master key of `slot` opened with `password`, if its digest matches.
    fn try_slot(
        &self,
        volume: &mut dyn ReadSeek,
        slot: &Keyslot,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, UnlockError> {
        // The area key has its own size (LUKS2 `area.key_size`); the merged
        // key material has the master key's.
        let mut derived = Zeroizing::new(vec![0; slot.area_key_bytes]);
        slot.kdf.derive(password, &mut derived, cancel)?;
        let sectors = slot.material_len.div_ceil(512) * 512;
        // At most MAX_MATERIAL rounded up to a sector.
        let mut material = Zeroizing::new(vec![0; usize::try_from(sectors).unwrap_or(0)]);
        volume.seek(SeekFrom::Start(slot.material))?;
        volume.read_exact(&mut material)?;
        let decryption = Decryption {
            cipher: slot.cipher.cipher(&derived)?,
            sector_size: 512,
            iv_unit: 512,
            iv_offset: 0,
        };
        decryption.decrypt_at(0, &mut material);
        let mut key = Zeroizing::new(vec![0; slot.key_bytes]);
        kdf::af_merge(slot.af_hash, &material, slot.stripes, &mut key);
        let mut check = Zeroizing::new(vec![0; self.digest.digest.len()]);
        kdf::pbkdf2(
            self.digest.hash,
            &key,
            &self.digest.salt,
            self.digest.iterations,
            &mut check,
            cancel,
        )?;
        // Compared in constant time.
        let difference = check
            .iter()
            .zip(&self.digest.digest)
            .fold(0, |acc, (a, b)| acc | (a ^ b));
        Ok((difference == 0).then_some(key))
    }
}

impl LockedVolume for LuksVolume {
    fn payload(&self) -> Region {
        self.payload
    }

    fn header_digest(&self) -> [u8; 32] {
        self.header_digest
    }

    fn unlock(
        &self,
        volume: &mut dyn ReadSeek,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Decryption, UnlockError> {
        let mut skipped = false;
        for slot in &self.keyslots {
            if cancel.is_cancelled() {
                return Err(DiskError::Cancelled.into());
            }
            if slot.kdf.check(&self.limits).is_err() {
                skipped = true;
                continue;
            }
            if let Some(key) = self.try_slot(volume, slot, password, cancel)? {
                debug_assert_eq!(key.len(), self.key_bytes);
                return Ok(Decryption {
                    cipher: self.cipher.cipher(&key)?,
                    sector_size: self.sector_size,
                    iv_unit: self.iv_unit,
                    iv_offset: self.iv_offset,
                });
            }
        }
        if skipped {
            // The password may belong to a keyslot above the limits.
            return Err(refused(kdf::KDF_TOO_COSTLY).into());
        }
        Err(UnlockError::WrongPassword)
    }
}

#[cfg(test)]
#[path = "luks_tests.rs"]
mod tests;

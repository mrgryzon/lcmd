//! `BitLocker` volumes (Windows 7 and later, `BitLocker` To Go). Their
//! metadata is only read; once unlocked, a volume whose conversion is
//! complete is written through an [`super::encrypting::EncryptingDevice`]
//! (the files of FAT and exFAT volumes in it can be changed).
//!
//! Follows the format description of libbde ("`BitLocker` Drive Encryption
//! (BDE) format", Joachim Metz, and its reader: `libbde_volume_header.c`,
//! `libbde_metadata*.c`, `libbde_sector_data.c`) and cryptsetup's
//! `lib/bitlk/bitlk.c`, checked against dislocker (`src/encryption/`,
//! `src/inouts/sectors.c`):
//!
//! - the volume header (first sector): boot entry point `EB 58 90` and
//!   `-FVE-FS-` (Windows 7 and later; offsets of the three FVE metadata
//!   blocks at 0xB0) or `MSWIN4.1` with the `BitLocker` GUID at 0x1A8 (To Go:
//!   the FAT32 "discovery volume" header; offsets at 0x1B8). Windows Vista
//!   volumes (`EB 52 90`, metadata version 1) are refused with a reason;
//! - each FVE metadata block: a 64-byte block header (`-FVE-FS-`, version 2,
//!   the encrypted volume size, the relocated volume header), a 48-byte
//!   metadata header (size, version 1, the encryption method) and metadata
//!   entries, followed by a validation with the CRC-32 of the block. The first
//!   block that parses and whose offsets agree with the volume header counts
//!   (one whose CRC matches is preferred);
//! - the entries: volume master key (VMK) entries with their key protector
//!   and properties (stretch key salt, AES-CCM encrypted key, clear key),
//!   the AES-CCM encrypted full volume encryption key (FVEK), and the volume
//!   header block (where the first sectors were moved, and how many). Windows
//!   8 and later append a record of type 5 to the volume header block whose
//!   flags say that a conversion is paused (0x40) or that the volume is being
//!   decrypted (0x100); their FVE states stay "encrypted" and the encrypted
//!   volume size covers the volume meanwhile (seen on volumes Windows Server
//!   2025 made: `manage-bde -pause` during encryption gives the flags 0x4A,
//!   during decryption 0x14A, a finished volume 0x0A, or 0x0B when only the
//!   used space was encrypted).
//!
//! Unlocking: a user password (SHA-256 of SHA-256 of its UTF-16LE form) or a
//! 48-digit recovery password (8 groups, each 11 times a 16-bit number; the
//! key is SHA-256 of the 16 bytes of numbers), each stretched with the VMK
//! entry's salt by 1 048 576 rounds of SHA-256 (cancellable), decrypts the
//! VMK with AES-CCM; a clear key protector (`BitLocker` suspended) holds the
//! key in the metadata and needs no password. The VMK decrypts the FVEK.
//! Other protectors (TPM, startup key file, smart card) are ignored; a volume
//! with none of these three is refused, listing the protectors it has.
//!
//! Sectors: AES-CBC 128/256 with the IV `AES(FVEK, byte offset)`, the same
//! with the Elephant diffuser (sector key from the tweak key, diffusers B
//! and A), AES-XTS 128/256 with the sector number as tweak. The first sectors
//! of the volume (the original boot sector) are read from where `BitLocker`
//! moved them (IVs from that location), the three 64 KiB metadata areas and
//! the moved header's own place read as zeros, and sectors at or above the
//! encrypted volume size are in plain (encryption in progress, paused, or
//! "used space only").
//!
//! Writing: every method above also encrypts ([`SectorCipher::encrypt`]:
//! the Elephant diffusers A and B run backwards, in the reverse order of
//! decrypting, after the sector key is applied, then AES-CBC). Writes honour
//! the same placement as reads: the first sectors go to where `BitLocker`
//! moved them (encrypted with the IVs of that place), and a write that
//! touches a metadata area, the moved header's own place or a sector stored
//! in plain is refused before anything is written
//! ([`SectorCipher::range_refusal`]). Only volumes whose conversion is
//! complete are written: the FVE block's current and next state both
//! "encrypted" (4, cryptsetup's `BITLK_STATE_NORMAL`; also for "used space
//! only" volumes once their conversion ended) and the encrypted volume size
//! covering the volume. A volume being encrypted or decrypted, a paused
//! conversion, and a suspended volume (a clear key protector) unlock for
//! reading only ([`SectorCipher::write_refusal`] says why). Windows 8 and
//! later do not record in the metadata which sectors a paused conversion has
//! reached: a volume whose record says it is being decrypted is refused (its
//! first sectors may be in plain already), and one whose encryption is paused
//! opens read-only (Windows encrypts the used space first).
use std::fmt;
use std::io::{self, SeekFrom};
use std::sync::Arc;

use aes::cipher::consts::{U12, U16};
use aes::cipher::{Array, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, InnerIvInit};
use aes::{Aes128, Aes256};
use ccm::aead::AeadInOut;
use ccm::{Ccm, KeyInit};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use super::cipher::{CipherSpec, Iv, Mode};
use super::kdf::CANCEL_CHECK;
use super::{
    Decryption, EncryptedVolume, LockedVolume, Placement, SectorCipher, UnlockError,
    invalid_header, refused,
};
use crate::archive::fat::Region;
use crate::archive::vdisk::filesystem::VolumeProbe;
use crate::archive::vdisk::{
    Category, DiskError, Fact, Item, Recognised, Refusal, le16, le32, le64,
};
use crate::n_;
use crate::vfs::{CancelToken, ReadSeek};

/// The signature of a volume header (Windows Vista and 7+) and of an FVE
/// metadata block.
pub const SIGNATURE: &[u8; 8] = b"-FVE-FS-";
/// The OEM name of a `BitLocker` To Go volume header.
pub const TO_GO_SIGNATURE: &[u8; 8] = b"MSWIN4.1";
/// The boot entry point of Windows 7 and later (and To Go).
const BOOT_WINDOWS_7: [u8; 3] = [0xEB, 0x58, 0x90];
/// The boot entry point of Windows Vista.
const BOOT_VISTA: [u8; 3] = [0xEB, 0x52, 0x90];
/// The `BitLocker` GUID (4967d63b-2e29-4ad8-8399-f6a339e3d001).
pub const GUID: [u8; 16] = [
    0x3B, 0xD6, 0x67, 0x49, 0x29, 0x2E, 0xD8, 0x4A, 0x83, 0x99, 0xF6, 0xA3, 0x39, 0xE3, 0xD0, 0x01,
];
/// The GUID of "used disk space only" (encrypt-on-write) volumes
/// (92a84d3b-dd80-4d0e-9e4e-b1e3284eaed8).
pub const GUID_USED_SPACE: [u8; 16] = [
    0x3B, 0x4D, 0xA8, 0x92, 0x80, 0xDD, 0x0E, 0x4D, 0x9E, 0x4E, 0xB1, 0xE3, 0x28, 0x4E, 0xAE, 0xD8,
];
/// Where the GUID and the metadata offsets lie (Windows 7+, To Go).
const GUID_AT: usize = 0xA0;
const TO_GO_GUID_AT: usize = 0x1A8;
/// The size of each FVE metadata area (read as zeros).
pub const METADATA_AREA: u64 = 64 * 1024;
/// The block header and the metadata header.
const BLOCK_HEADER: usize = 64;
const METADATA_HEADER: usize = 48;
/// Most bytes of metadata (header and entries) in a block.
const MAX_METADATA: usize = 64 * 1024 - BLOCK_HEADER;
/// Most bytes of the moved volume header (Windows moves 8 KiB).
pub const MAX_VOLUME_HEADER: u64 = 1 << 20;
/// Most key protectors looked at.
pub const MAX_PROTECTORS: usize = 32;
/// The rounds of the SHA-256 key stretching.
pub const STRETCH_ROUNDS: u64 = 0x10_0000;
/// Most bytes of an AES-CCM encrypted key (a key entry and its key).
const MAX_ENCRYPTED_KEY: usize = 12 + 64;

/// Key protector types (the VMK entry's protection field).
const PROTECTOR_CLEAR_KEY: u16 = 0x0000;
const PROTECTOR_RECOVERY: u16 = 0x0800;
const PROTECTOR_PASSWORD: u16 = 0x2000;

/// Refused: a Windows Vista volume.
pub const VISTA_MESSAGE: &str = n_!("BitLocker volumes of Windows Vista are not supported");
/// Refused: no key protector opens with a password or a recovery key.
pub const NO_PROTECTOR_MESSAGE: &str = n_!(
    "this BitLocker volume opens only with a TPM, a startup key file or a smart card, which are not supported"
);
/// Refused: an encryption method lcmd does not know.
pub const METHOD_MESSAGE: &str =
    n_!("the encryption method of this BitLocker volume is not supported");
/// Why the files of a suspended volume (a clear key protector) are
/// read-only.
pub const SUSPENDED_WRITE_MESSAGE: &str =
    // Translators: shown for the files of a BitLocker volume whose
    // protection is suspended in Windows (its key is stored unprotected).
    n_!(
        "BitLocker is suspended on this volume, so its files are not changed: resume BitLocker in Windows first"
    );
/// Why the files of a volume being encrypted are read-only.
pub const ENCRYPTING_WRITE_MESSAGE: &str =
    // Translators: shown for the files of a BitLocker volume that Windows
    // has not finished encrypting.
    n_!(
        "This BitLocker volume is still being encrypted: its files can be changed once Windows has finished"
    );
/// Why the files of a volume being decrypted are read-only.
pub const DECRYPTING_WRITE_MESSAGE: &str =
    // Translators: shown for the files of a BitLocker volume that Windows
    // has not finished decrypting.
    n_!(
        "This BitLocker volume is being decrypted: its files can be changed once Windows has finished"
    );
/// Why the files of a volume whose conversion is paused are read-only.
pub const PAUSED_WRITE_MESSAGE: &str =
    // Translators: shown for the files of a BitLocker volume whose
    // encryption or decryption was paused in Windows.
    n_!(
        "The encryption or decryption of this BitLocker volume is paused: its files can be changed once Windows has finished it"
    );
/// Refused: a volume Windows 8 or later is decrypting (the record of the
/// volume header block says so): which sectors are still encrypted is not
/// recorded in the metadata.
pub const DECRYPTING_MESSAGE: &str =
    // Translators: shown instead of the files of a BitLocker volume that
    // Windows was decrypting when it was detached.
    n_!(
        "Windows is decrypting this BitLocker volume: open it once the decryption has finished (resume it in Windows if it is paused)"
    );
/// Refused: a write into the metadata of a volume (a metadata area or the
/// moved volume header), which reads as zeros.
pub const METADATA_WRITE_MESSAGE: &str = n_!("write into the BitLocker metadata");
/// Refused: a write into the part of a volume stored in plain.
pub const PLAIN_WRITE_MESSAGE: &str = n_!("write into the unencrypted part of a BitLocker volume");

/// The conversion states of an FVE metadata block (its current and next
/// state): only volumes whose both states are [`STATE_ENCRYPTED`] are written.
const STATE_DECRYPTED: u16 = 1;
const STATE_ENCRYPTED: u16 = 4;
const STATE_PAUSED: u16 = 5;

/// The record Windows 8 and later append to the volume header block entry
/// (after its offset and size): type, size, 4 bytes, then the conversion
/// flags.
const CONVERSION_RECORD: u16 = 5;
/// Where the record starts in the entry's payload, and its smallest size.
const CONVERSION_RECORD_AT: usize = 16;
const CONVERSION_RECORD_MIN: usize = 12;
/// The conversion of the volume is paused.
const FLAG_PAUSED: u32 = 0x40;
/// The volume is being decrypted.
const FLAG_DECRYPTING: u32 = 0x100;

/// `BitLocker`.
pub struct BitLocker;

/// The layout of a volume header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Vista,
    /// Windows 7 and later (`used_space`: the "used disk space only" GUID).
    Windows7 {
        used_space: bool,
    },
    ToGo,
}

impl Layout {
    /// The layout of the volume header `head` (its first sector), if it is a
    /// `BitLocker` one.
    fn of(head: &[u8]) -> Option<Self> {
        let guid = |at: usize| head.get(at..at + 16);
        let is_guid =
            |at: usize| guid(at) == Some(&GUID[..]) || guid(at) == Some(&GUID_USED_SPACE[..]);
        if head.get(3..11) == Some(SIGNATURE) {
            return Some(
                if head.get(..3) == Some(&BOOT_VISTA[..]) || !is_guid(GUID_AT) {
                    Self::Vista
                } else {
                    Self::Windows7 {
                        used_space: guid(GUID_AT) == Some(&GUID_USED_SPACE[..]),
                    }
                },
            );
        }
        (head.get(3..11) == Some(TO_GO_SIGNATURE)
            && head.get(..3) == Some(&BOOT_WINDOWS_7[..])
            && is_guid(TO_GO_GUID_AT))
        .then_some(Self::ToGo)
    }

    /// Where the metadata offsets lie in the volume header.
    fn offsets_at(self) -> usize {
        match self {
            Self::ToGo => TO_GO_GUID_AT + 16,
            Self::Vista | Self::Windows7 { .. } => GUID_AT + 16,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Vista => "Windows Vista",
            Self::Windows7 { used_space: false } => "Windows 7 or later",
            Self::Windows7 { used_space: true } => "Windows 7 or later, used space only",
            Self::ToGo => "BitLocker To Go",
        }
    }
}

/// An encryption method (the metadata header's field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Elephant128,
    Elephant256,
    Cbc128,
    Cbc256,
    Xts128,
    Xts256,
}

impl Method {
    fn of(raw: u16) -> Option<Self> {
        Some(match raw {
            0x8000 => Self::Elephant128,
            0x8001 => Self::Elephant256,
            0x8002 => Self::Cbc128,
            0x8003 => Self::Cbc256,
            0x8004 => Self::Xts128,
            0x8005 => Self::Xts256,
            _ => return None,
        })
    }

    fn text(self) -> &'static str {
        match self {
            Self::Elephant128 => "AES-CBC 128-bit with Elephant diffuser",
            Self::Elephant256 => "AES-CBC 256-bit with Elephant diffuser",
            Self::Cbc128 => "AES-CBC 128-bit",
            Self::Cbc256 => "AES-CBC 256-bit",
            Self::Xts128 => "AES-XTS 128-bit",
            Self::Xts256 => "AES-XTS 256-bit",
        }
    }

    /// The bytes of the FVEK key data this method uses (at least).
    fn key_bytes(self) -> usize {
        match self {
            Self::Cbc128 => 16,
            Self::Cbc256 | Self::Xts128 => 32,
            // The CBC key at 0, the tweak key at 32.
            Self::Elephant128 => 48,
            Self::Elephant256 | Self::Xts256 => 64,
        }
    }
}

/// The name of a key protector type.
fn protector_name(kind: u16) -> &'static str {
    match kind {
        PROTECTOR_CLEAR_KEY => "clear key",
        0x0100 => "TPM",
        0x0200 => "startup key",
        0x0500 => "TPM and PIN",
        PROTECTOR_RECOVERY => "recovery password",
        0x1000 => "smart card",
        PROTECTOR_PASSWORD => "password",
        _ => "unknown",
    }
}

/// An AES-CCM encrypted key: nonce, MAC, encrypted data.
#[derive(Clone)]
struct EncryptedKey {
    nonce: [u8; 12],
    tag: [u8; 16],
    data: Vec<u8>,
}

impl EncryptedKey {
    fn parse(payload: &[u8]) -> Result<Self, DiskError> {
        if payload.len() <= 28 || payload.len() - 28 > MAX_ENCRYPTED_KEY {
            return Err(invalid_header());
        }
        let mut nonce = [0; 12];
        nonce.copy_from_slice(&payload[..12]);
        let mut tag = [0; 16];
        tag.copy_from_slice(&payload[12..28]);
        Ok(Self {
            nonce,
            tag,
            data: payload[28..].to_vec(),
        })
    }

    /// The key entry this decrypts to with `key` (32 bytes), checked: its
    /// key bytes and the encryption method it names. `None` when the MAC
    /// does not match (a wrong key).
    fn open(&self, key: &[u8]) -> Option<(u32, Zeroizing<Vec<u8>>)> {
        let cipher = Ccm::<Aes256, U16, U12>::new_from_slice(key).ok()?;
        let mut data = Zeroizing::new(self.data.clone());
        cipher
            .decrypt_inout_detached(
                &Array::from(self.nonce),
                &[],
                (&mut data[..]).into(),
                &Array::from(self.tag),
            )
            .ok()?;
        // A key entry: size, type, value type 1 (key), version, method, key.
        if data.len() < 13 || usize::from(le16(&data, 0)) != data.len() || le16(&data, 4) != 1 {
            return None;
        }
        Some((le32(&data, 8), Zeroizing::new(data[12..].to_vec())))
    }
}

/// One key protector of the volume master key.
#[derive(Clone)]
struct Protector {
    /// The protection type (raw).
    kind: u16,
    salt: Option<[u8; 16]>,
    /// The VMK, encrypted with the protector's key.
    vmk: Option<EncryptedKey>,
    /// The protector's key itself (clear key protectors).
    clear_key: Option<Zeroizing<Vec<u8>>>,
}

impl fmt::Debug for Protector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Protector")
            .field("kind", &protector_name(self.kind))
            .finish_non_exhaustive()
    }
}

impl Protector {
    /// Whether lcmd can use it.
    fn usable(&self) -> bool {
        match self.kind {
            PROTECTOR_PASSWORD | PROTECTOR_RECOVERY => self.salt.is_some() && self.vmk.is_some(),
            PROTECTOR_CLEAR_KEY => self.clear_key.is_some() && self.vmk.is_some(),
            _ => false,
        }
    }
}

/// The parsed metadata of one FVE block.
struct Metadata {
    /// The bytes it was parsed from (block and entries), for the header digest.
    bytes: Vec<u8>,
    version: u16,
    method: u16,
    /// The current and the next conversion state.
    state: (u16, u16),
    /// The flags of the conversion record (0 without one).
    flags: u32,
    encrypted_size: u64,
    /// Where the first sectors were moved, and how many bytes they are.
    header: Region,
    protectors: Vec<Protector>,
    fvek: Option<EncryptedKey>,
}

/// One metadata entry: type, value type and payload.
struct Entry<'a> {
    kind: u16,
    value: u16,
    payload: &'a [u8],
}

/// The entries of `data` (until the end or a zero size).
fn entries(data: &[u8]) -> Result<Vec<Entry<'_>>, DiskError> {
    let mut out = Vec::new();
    let mut at = 0;
    while data.len() - at >= 8 {
        let size = usize::from(le16(data, at));
        if size == 0 {
            break;
        }
        if size < 8 || size > data.len() - at {
            return Err(invalid_header());
        }
        out.push(Entry {
            kind: le16(data, at + 2),
            value: le16(data, at + 4),
            payload: &data[at + 8..at + size],
        });
        at += size;
    }
    Ok(out)
}

fn protector(payload: &[u8]) -> Result<Protector, DiskError> {
    // Identifier, modification time, unknown, protection type; properties.
    if payload.len() < 28 {
        return Err(invalid_header());
    }
    let mut protector = Protector {
        kind: le16(payload, 26),
        salt: None,
        vmk: None,
        clear_key: None,
    };
    for property in entries(&payload[28..])? {
        match property.value {
            // Stretch key: encryption method, salt.
            3 if property.payload.len() >= 20 => {
                let mut salt = [0; 16];
                salt.copy_from_slice(&property.payload[4..20]);
                protector.salt = Some(salt);
            }
            5 if protector.vmk.is_none() => {
                protector.vmk = Some(EncryptedKey::parse(property.payload)?);
            }
            // Key: encryption method, key.
            1 if property.payload.len() == 4 + 32 => {
                protector.clear_key = Some(Zeroizing::new(property.payload[4..].to_vec()));
            }
            _ => {}
        }
    }
    Ok(protector)
}

/// Parses the FVE metadata block `bytes` (block header, metadata header,
/// entries) of a volume whose sectors are `sector` bytes.
fn metadata(bytes: Vec<u8>, sector: u64) -> Result<Metadata, DiskError> {
    let version = le16(&bytes, 10);
    let size = le32(&bytes, BLOCK_HEADER) as usize;
    let mut header = Region {
        offset: le64(&bytes, 56),
        len: u64::from(le32(&bytes, 28)) * sector,
    };
    let mut protectors = Vec::new();
    let mut fvek = None;
    let mut flags = 0;
    for entry in entries(&bytes[BLOCK_HEADER + METADATA_HEADER..BLOCK_HEADER + size])? {
        match (entry.kind, entry.value) {
            (2, 8) if protectors.len() < MAX_PROTECTORS => {
                protectors.push(protector(entry.payload)?);
            }
            (3, 5) if fvek.is_none() => fvek = Some(EncryptedKey::parse(entry.payload)?),
            (0xF, 0xF) if entry.payload.len() >= 16 => {
                header = Region {
                    offset: le64(entry.payload, 0),
                    len: le64(entry.payload, 8),
                };
                flags = conversion_flags(entry.payload);
            }
            _ => {}
        }
    }
    Ok(Metadata {
        version,
        method: le16(&bytes, BLOCK_HEADER + 36),
        state: (le16(&bytes, 12), le16(&bytes, 14)),
        flags,
        encrypted_size: le64(&bytes, 16),
        header,
        protectors,
        fvek,
        bytes,
    })
}

/// The flags of the conversion record in the payload of a volume header
/// block entry, or 0 when it has none (Windows 7, or a record that does not
/// fit the entry).
fn conversion_flags(payload: &[u8]) -> u32 {
    let Some(record) = payload.get(CONVERSION_RECORD_AT..) else {
        return 0;
    };
    if record.len() < CONVERSION_RECORD_MIN || le16(record, 0) != CONVERSION_RECORD {
        return 0;
    }
    let size = usize::from(le16(record, 2));
    if !(CONVERSION_RECORD_MIN..=record.len()).contains(&size) {
        return 0;
    }
    le32(record, 8)
}

/// Reads `buffer` at `offset` of the volume; `false` when it lies beyond its
/// end.
type ReadAt<'a> = dyn FnMut(u64, &mut [u8]) -> io::Result<bool> + 'a;

/// The FVE metadata block at `offset`, if it is one: `Ok(None)` when its
/// headers are not those of a block, an error when they are but the rest is
/// damaged. Also says whether its CRC-32 matched.
fn block_at(
    read: &mut ReadAt<'_>,
    offset: u64,
    offsets: [u64; 3],
    sector: u64,
) -> Result<Option<(Metadata, bool)>, DiskError> {
    let mut headers = vec![0; BLOCK_HEADER + METADATA_HEADER];
    if !read(offset, &mut headers)? || &headers[..8] != SIGNATURE {
        return Ok(None);
    }
    let version = le16(&headers, 10);
    if version == 1 {
        return Err(refused(VISTA_MESSAGE));
    }
    let size = le32(&headers, BLOCK_HEADER) as usize;
    if version != 2
        || !(METADATA_HEADER..=MAX_METADATA).contains(&size)
        || le32(&headers, BLOCK_HEADER + 4) != 1
        || le32(&headers, BLOCK_HEADER + 8) as usize != METADATA_HEADER
        || le32(&headers, BLOCK_HEADER + 12) as usize != size
        || (0..3).any(|index| le64(&headers, 32 + 8 * index) != offsets[index])
    {
        return Ok(None);
    }
    // At most 64 KiB.
    let mut bytes = vec![0; BLOCK_HEADER + size];
    if !read(offset, &mut bytes)? {
        return Ok(None);
    }
    let crc_ok = crc_matches(read, offset, usize::from(le16(&bytes, 8)) * 16)?;
    Ok(Some((metadata(bytes, sector)?, crc_ok)))
}

/// Whether the validation after the block at `offset` holds the CRC-32 of
/// its first `checked` bytes (the block header's size field, in 16-byte
/// units): size, version, CRC-32.
fn crc_matches(read: &mut ReadAt<'_>, offset: u64, checked: usize) -> io::Result<bool> {
    if !(BLOCK_HEADER + METADATA_HEADER..=MAX_METADATA).contains(&checked) {
        return Ok(false);
    }
    let Some(at) = offset.checked_add(checked as u64) else {
        return Ok(false);
    };
    let mut validation = [0; 8];
    let mut block = vec![0; checked];
    Ok(read(at, &mut validation)?
        && read(offset, &mut block)?
        && le32(&validation, 4) == crc32fast::hash(&block))
}

/// What the volume header says.
struct VolumeHeader {
    layout: Layout,
    sector: u64,
    offsets: [u64; 3],
    bytes: [u8; 512],
}

fn volume_header(read: &mut ReadAt<'_>) -> Result<VolumeHeader, DiskError> {
    let mut bytes = [0; 512];
    if !read(0, &mut bytes)? {
        return Err(invalid_header());
    }
    let layout = Layout::of(&bytes).ok_or_else(invalid_header)?;
    let sector = match le16(&bytes, 11) {
        // cryptsetup reads 0 as 512.
        0 => 512,
        size @ (512 | 1024 | 2048 | 4096) => u64::from(size),
        _ => return Err(invalid_header()),
    };
    let at = layout.offsets_at();
    let offsets = [
        le64(&bytes, at),
        le64(&bytes, at + 8),
        le64(&bytes, at + 16),
    ];
    Ok(VolumeHeader {
        layout,
        sector,
        offsets,
        bytes,
    })
}

/// The first usable metadata block of the volume: one whose CRC matches if
/// any, else the first that parses.
fn first_block(read: &mut ReadAt<'_>, header: &VolumeHeader) -> Result<Metadata, DiskError> {
    let mut fallback = None;
    let mut error = None;
    for offset in header.offsets {
        match block_at(read, offset, header.offsets, header.sector) {
            Ok(Some((block, true))) => return Ok(block),
            Ok(Some((block, false))) => {
                fallback.get_or_insert(block);
            }
            Ok(None) => {}
            Err(DiskError::Io(error)) => return Err(DiskError::Io(error)),
            Err(other) => {
                error.get_or_insert(other);
            }
        }
    }
    fallback.ok_or_else(|| error.unwrap_or_else(invalid_header))
}

/// The volume `volume` of `len` bytes as a reader of ranges.
fn reader(
    volume: &mut dyn ReadSeek,
    len: u64,
) -> impl FnMut(u64, &mut [u8]) -> io::Result<bool> + '_ {
    move |offset, buffer| {
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > len)
        {
            return Ok(false);
        }
        volume.seek(SeekFrom::Start(offset))?;
        volume.read_exact(buffer)?;
        Ok(true)
    }
}

/// A refusal of the encrypted volume with `items`.
fn refused_with_items(message: &'static str, items: Vec<Item>) -> DiskError {
    DiskError::Refused(Box::new(Refusal {
        category: Category::Encrypted,
        message: crate::i18n::gettext(message),
        items,
        facts: Vec::new(),
    }))
}

impl EncryptedVolume for BitLocker {
    fn id(&self) -> &'static str {
        "bitlocker"
    }

    fn recognised(&self) -> Recognised {
        Recognised::BitLocker
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        Ok(Layout::of(probe.head()).map(|_| "BitLocker"))
    }

    fn bare_volume(&self, head: &[u8], len: u64) -> bool {
        Layout::of(head).is_some() && len >= 512
    }

    fn open(
        &self,
        volume: &mut dyn ReadSeek,
        len: u64,
    ) -> Result<Box<dyn LockedVolume>, DiskError> {
        Ok(Box::new(open(volume, len)?))
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        facts(probe)
    }

    /// Unlocked volumes whose conversion is complete; the others say why not
    /// ([`SectorCipher::write_refusal`]).
    fn writes(&self) -> bool {
        true
    }
}

/// The facts of a `BitLocker` volume: its version, encryption method and key
/// protectors (and how much is encrypted, when not all of it).
pub fn facts(probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
    let len = probe.len();
    let mut read = |offset: u64, buffer: &mut [u8]| probe.read_at(offset, buffer);
    let header = match volume_header(&mut read) {
        Ok(header) => header,
        Err(DiskError::Io(error)) => return Err(error),
        Err(_) => return Ok(Vec::new()),
    };
    let mut facts = vec![
        Fact::new(n_!("Version"), header.layout.text()),
        Fact::new(n_!("Sector size"), format!("{} bytes", header.sector)),
    ];
    let block = match first_block(&mut read, &header) {
        Ok(block) => block,
        Err(DiskError::Io(error)) => return Err(error),
        Err(_) => return Ok(facts),
    };
    facts.push(Fact::new(
        n_!("Encryption"),
        Method::of(block.method).map_or_else(
            || format!("unknown (0x{:04X})", block.method),
            |method| method.text().to_owned(),
        ),
    ));
    let mut protectors: Vec<&str> = Vec::new();
    for protector in &block.protectors {
        let name = protector_name(protector.kind);
        if !protectors.contains(&name) {
            protectors.push(name);
        }
    }
    facts.push(Fact::new(n_!("Key protectors"), protectors.join(", ")));
    if block.encrypted_size < len {
        facts.push(Fact::new(
            n_!("Encrypted"),
            format!("{} of {len} bytes", block.encrypted_size),
        ));
    }
    let conversion = Conversion::of(block.state, block.flags);
    if block.flags & (FLAG_PAUSED | FLAG_DECRYPTING) != 0 {
        facts.push(Fact::new(
            n_!("Conversion"),
            format!("{} (flags 0x{:X})", conversion.text(), block.flags),
        ));
    } else if block.state != (STATE_ENCRYPTED, STATE_ENCRYPTED) {
        facts.push(Fact::new(
            n_!("Conversion"),
            format!(
                "{} (state {}, next {})",
                conversion.text(),
                block.state.0,
                block.state.1
            ),
        ));
    }
    Ok(facts)
}

/// How far the conversion of a volume is, by its FVE states and the flags of
/// its conversion record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conversion {
    Complete,
    Paused,
    Decrypting,
    /// Switching towards "encrypted", encrypt-on-write being activated, or
    /// any other state.
    Encrypting,
}

impl Conversion {
    /// What the states `state` (current, next) and the conversion record's
    /// `flags` mean.
    fn of(state: (u16, u16), flags: u32) -> Self {
        if flags & FLAG_DECRYPTING != 0 {
            return Self::Decrypting;
        }
        if flags & FLAG_PAUSED != 0 {
            return Self::Paused;
        }
        match state {
            (STATE_ENCRYPTED, STATE_ENCRYPTED) => Self::Complete,
            (STATE_PAUSED, _) => Self::Paused,
            (_, STATE_DECRYPTED) => Self::Decrypting,
            _ => Self::Encrypting,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Paused => "paused",
            Self::Decrypting => "decrypting",
            Self::Encrypting => "encrypting",
        }
    }
}

/// Why a volume whose metadata says `state` (current, next) and `flags`
/// (its conversion record), encrypted up to `encrypted_size` of its `len`
/// bytes, is not written (a message id), or `None` when its conversion is
/// complete.
fn conversion_refusal(
    state: (u16, u16),
    flags: u32,
    encrypted_size: u64,
    len: u64,
) -> Option<&'static str> {
    match Conversion::of(state, flags) {
        Conversion::Complete if encrypted_size >= len => None,
        Conversion::Paused => Some(PAUSED_WRITE_MESSAGE),
        Conversion::Decrypting => Some(DECRYPTING_WRITE_MESSAGE),
        Conversion::Complete | Conversion::Encrypting => Some(ENCRYPTING_WRITE_MESSAGE),
    }
}

/// Reads and checks the `BitLocker` metadata of `volume` (`len` bytes).
fn open(volume: &mut dyn ReadSeek, len: u64) -> Result<BitLockerVolume, DiskError> {
    let mut read = reader(volume, len);
    let header = volume_header(&mut read)?;
    if header.layout == Layout::Vista {
        return Err(refused(VISTA_MESSAGE));
    }
    let block = first_block(&mut read, &header)?;
    let Some(method) = Method::of(block.method) else {
        return Err(refused_with_items(
            METHOD_MESSAGE,
            vec![Item::new(
                "encryption method",
                format!("0x{:04X}", block.method),
            )],
        ));
    };
    let sector = header.sector;
    let moved = block.header;
    if moved.len == 0
        || moved.len > MAX_VOLUME_HEADER
        || moved.len % sector != 0
        || moved.offset % sector != 0
        || moved.offset < moved.len
        || moved
            .offset
            .checked_add(moved.len)
            .is_none_or(|end| end > len)
        || header
            .offsets
            .iter()
            .any(|offset| *offset % sector != 0 || *offset >= len)
    {
        return Err(invalid_header());
    }
    if block.fvek.is_none() {
        return Err(invalid_header());
    }
    if block.flags & FLAG_DECRYPTING != 0 {
        return Err(refused_with_items(
            DECRYPTING_MESSAGE,
            vec![Item::new(
                "conversion flags",
                format!("0x{:X}", block.flags),
            )],
        ));
    }
    if !block.protectors.iter().any(Protector::usable) {
        let items = block
            .protectors
            .iter()
            .map(|protector| {
                Item::new(
                    "VMK protection",
                    format!(
                        "0x{:04X} ({})",
                        protector.kind,
                        protector_name(protector.kind)
                    ),
                )
            })
            .collect();
        return Err(refused_with_items(NO_PROTECTOR_MESSAGE, items));
    }
    let mut digest = Sha256::new();
    digest.update(header.bytes);
    digest.update(&block.bytes);
    let areas: Vec<Region> = header
        .offsets
        .iter()
        .map(|offset| Region {
            offset: *offset,
            len: METADATA_AREA,
        })
        .collect();
    let mut zeros = areas.clone();
    zeros.push(moved);
    Ok(BitLockerVolume {
        layout: header.layout,
        version: block.version,
        method,
        sector,
        len,
        state: block.state,
        flags: block.flags,
        encrypted_size: block.encrypted_size,
        moved,
        areas,
        zeros,
        protectors: block.protectors,
        fvek: block.fvek,
        header_digest: digest.finalize().into(),
    })
}

/// A checked `BitLocker` volume, locked.
#[derive(Clone)]
struct BitLockerVolume {
    layout: Layout,
    version: u16,
    method: Method,
    sector: u64,
    len: u64,
    /// The current and the next conversion state.
    state: (u16, u16),
    /// The flags of the conversion record (0 without one).
    flags: u32,
    encrypted_size: u64,
    /// Where the first sectors of the volume are stored, and how many bytes.
    moved: Region,
    /// The three FVE metadata areas.
    areas: Vec<Region>,
    /// The ranges that read as zeros (metadata areas, the moved header's place).
    zeros: Vec<Region>,
    protectors: Vec<Protector>,
    fvek: Option<EncryptedKey>,
    header_digest: [u8; 32],
}

impl fmt::Debug for BitLockerVolume {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BitLockerVolume")
            .field("layout", &self.layout)
            .field("version", &self.version)
            .field("method", &self.method)
            .field("sector", &self.sector)
            .field("state", &self.state)
            .field("flags", &self.flags)
            .field("encrypted_size", &self.encrypted_size)
            .field("protectors", &self.protectors)
            .finish_non_exhaustive()
    }
}

/// The SHA-256 key stretching of `BitLocker`: rounds over {last hash,
/// initial hash, salt, counter}; cancellable every [`CANCEL_CHECK`] rounds.
fn stretch(
    initial: &[u8; 32],
    salt: &[u8; 16],
    rounds: u64,
    cancel: &CancelToken,
) -> Result<Zeroizing<[u8; 32]>, DiskError> {
    let mut data = Zeroizing::new([0_u8; 88]);
    data[32..64].copy_from_slice(initial);
    data[64..80].copy_from_slice(salt);
    for count in 0..rounds {
        if count % u64::from(CANCEL_CHECK) == 0 && cancel.is_cancelled() {
            return Err(DiskError::Cancelled);
        }
        data[80..].copy_from_slice(&count.to_le_bytes());
        let mut digest = Sha256::digest(&data[..]);
        data[..32].copy_from_slice(&digest);
        digest.as_mut_slice().zeroize();
    }
    let mut key = Zeroizing::new([0; 32]);
    key.copy_from_slice(&data[..32]);
    Ok(key)
}

/// The initial hash of a user password: SHA-256 of SHA-256 of UTF-16LE.
fn password_hash(password: &str) -> Zeroizing<[u8; 32]> {
    let mut utf16 = Zeroizing::new(Vec::with_capacity(password.len() * 2));
    for unit in password.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let mut first = Sha256::digest(&utf16[..]);
    let mut hash = Zeroizing::new([0; 32]);
    hash.copy_from_slice(&Sha256::digest(first));
    first.as_mut_slice().zeroize();
    hash
}

/// The initial hash of a recovery password (48 digits; dashes and spaces
/// between them are ignored), if `text` is one: SHA-256 of the 8 numbers
/// (each group divided by 11) as 16-bit little-endian values.
fn recovery_hash(text: &str) -> Option<Zeroizing<[u8; 32]>> {
    let digits: Zeroizing<Vec<u8>> = Zeroizing::new(
        text.bytes()
            .filter(|byte| *byte != b'-' && !byte.is_ascii_whitespace())
            .collect(),
    );
    if digits.len() != 48 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut raw = Zeroizing::new([0_u8; 16]);
    for (index, group) in digits.as_chunks::<6>().0.iter().enumerate() {
        let value = group
            .iter()
            .fold(0_u32, |value, digit| value * 10 + u32::from(digit - b'0'));
        if value % 11 != 0 || value / 11 > u32::from(u16::MAX) {
            return None;
        }
        let number = u16::try_from(value / 11).ok()?;
        raw[index * 2..index * 2 + 2].copy_from_slice(&number.to_le_bytes());
    }
    let mut hash = Zeroizing::new([0; 32]);
    hash.copy_from_slice(&Sha256::digest(&raw[..]));
    Some(hash)
}

impl BitLockerVolume {
    /// The sector cipher of the FVEK key data `key`.
    fn cipher(&self, key: &[u8]) -> Result<Arc<dyn SectorCipher>, DiskError> {
        let wanted = self.method.key_bytes();
        let fits = match self.method {
            Method::Xts128 | Method::Xts256 => key.len() == wanted,
            _ => key.len() >= wanted,
        };
        if !fits {
            return Err(invalid_header());
        }
        let engine = match self.method {
            Method::Xts128 | Method::Xts256 => Engine::Xts(
                CipherSpec {
                    mode: Mode::Xts,
                    iv: Iv::Plain64,
                }
                .cipher(key)?,
            ),
            Method::Cbc128 => Engine::Cbc(Box::new((Aes::new(&key[..16])?, None))),
            Method::Cbc256 => Engine::Cbc(Box::new((Aes::new(&key[..32])?, None))),
            Method::Elephant128 => Engine::Cbc(Box::new((
                Aes::new(&key[..16])?,
                Some(Aes::new(&key[32..48])?),
            ))),
            Method::Elephant256 => Engine::Cbc(Box::new((
                Aes::new(&key[..32])?,
                Some(Aes::new(&key[32..64])?),
            ))),
        };
        // A suspended volume first: its conversion may be complete.
        let refusal = if self.needs_password() {
            conversion_refusal(self.state, self.flags, self.encrypted_size, self.len)
        } else {
            Some(SUSPENDED_WRITE_MESSAGE)
        };
        Ok(Arc::new(BitLockerSectors {
            method: self.method,
            engine,
            sector: self.sector,
            encrypted_size: self.encrypted_size,
            moved: self.moved,
            areas: self.areas.clone(),
            zeros: self.zeros.clone(),
            refusal,
        }))
    }

    /// The FVEK opened with the VMK `vmk`, as a decryption.
    fn decryption(&self, vmk: &[u8]) -> Result<Option<Decryption>, DiskError> {
        let Some(fvek) = &self.fvek else {
            return Err(invalid_header());
        };
        let Some((_, key)) = fvek.open(vmk) else {
            return Ok(None);
        };
        let sector = u32::try_from(self.sector).map_err(|_| invalid_header())?;
        Ok(Some(Decryption {
            cipher: self.cipher(&key)?,
            sector_size: sector,
            iv_unit: sector,
            iv_offset: 0,
        }))
    }

    /// The volume opened with the key `key` of `protector`, if it opens.
    fn try_key(&self, protector: &Protector, key: &[u8]) -> Result<Option<Decryption>, DiskError> {
        let Some(vmk) = protector.vmk.as_ref().and_then(|vmk| vmk.open(key)) else {
            return Ok(None);
        };
        if vmk.1.len() != 32 {
            return Err(invalid_header());
        }
        match self.decryption(&vmk.1)? {
            Some(decryption) => Ok(Some(decryption)),
            // The VMK opened, the FVEK did not: damaged metadata.
            None => Err(invalid_header()),
        }
    }
}

impl LockedVolume for BitLockerVolume {
    fn payload(&self) -> Region {
        Region {
            offset: 0,
            len: self.len,
        }
    }

    fn header_digest(&self) -> [u8; 32] {
        self.header_digest
    }

    fn needs_password(&self) -> bool {
        !self
            .protectors
            .iter()
            .any(|protector| protector.kind == PROTECTOR_CLEAR_KEY && protector.usable())
    }

    fn unlock(
        &self,
        _volume: &mut dyn ReadSeek,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Decryption, UnlockError> {
        for protector in &self.protectors {
            if protector.kind == PROTECTOR_CLEAR_KEY
                && let Some(key) = &protector.clear_key
                && let Some(decryption) = self.try_key(protector, key)?
            {
                return Ok(decryption);
            }
        }
        let text = std::str::from_utf8(password).ok();
        let user = text.map(password_hash);
        let recovery = text.and_then(recovery_hash);
        for protector in self
            .protectors
            .iter()
            .filter(|protector| protector.usable())
        {
            if cancel.is_cancelled() {
                return Err(DiskError::Cancelled.into());
            }
            let initial = match protector.kind {
                PROTECTOR_PASSWORD => user.as_ref(),
                PROTECTOR_RECOVERY => recovery.as_ref(),
                _ => None,
            };
            let (Some(initial), Some(salt)) = (initial, &protector.salt) else {
                continue;
            };
            let key = stretch(initial, salt, STRETCH_ROUNDS, cancel)?;
            if let Some(decryption) = self.try_key(protector, &key[..])? {
                return Ok(decryption);
            }
        }
        Err(UnlockError::WrongPassword)
    }
}

/// AES with a 128- or 256-bit key.
enum Aes {
    A128(Aes128),
    A256(Aes256),
}

impl Aes {
    fn new(key: &[u8]) -> Result<Self, DiskError> {
        let bad = |_| refused(super::cipher::UNSUPPORTED_CIPHER);
        Ok(match key.len() {
            16 => Self::A128(Aes128::new_from_slice(key).map_err(bad)?),
            32 => Self::A256(Aes256::new_from_slice(key).map_err(bad)?),
            _ => return Err(refused(super::cipher::UNSUPPORTED_CIPHER)),
        })
    }

    fn encrypt(&self, block: &mut Array<u8, U16>) {
        match self {
            Self::A128(aes) => aes.encrypt_block(block),
            Self::A256(aes) => aes.encrypt_block(block),
        }
    }

    fn cbc_decrypt(&self, iv: &Array<u8, U16>, data: &mut [u8]) {
        let (blocks, _) = Array::<u8, U16>::slice_as_chunks_mut(data);
        match self {
            Self::A128(aes) => {
                cbc::Decryptor::inner_iv_init(aes.clone(), iv).decrypt_blocks(blocks);
            }
            Self::A256(aes) => {
                cbc::Decryptor::inner_iv_init(aes.clone(), iv).decrypt_blocks(blocks);
            }
        }
    }

    fn cbc_encrypt(&self, iv: &Array<u8, U16>, data: &mut [u8]) {
        let (blocks, _) = Array::<u8, U16>::slice_as_chunks_mut(data);
        match self {
            Self::A128(aes) => {
                cbc::Encryptor::inner_iv_init(aes.clone(), iv).encrypt_blocks(blocks);
            }
            Self::A256(aes) => {
                cbc::Encryptor::inner_iv_init(aes.clone(), iv).encrypt_blocks(blocks);
            }
        }
    }
}

enum Engine {
    /// AES-XTS with the sector number as tweak (`aes-xts-plain64`).
    Xts(Arc<dyn SectorCipher>),
    /// AES-CBC with the encrypted byte offset as IV; with the Elephant
    /// diffuser when the tweak key is given (boxed: key schedules are large).
    Cbc(Box<(Aes, Option<Aes>)>),
}

/// The sectors of an unlocked `BitLocker` volume.
struct BitLockerSectors {
    method: Method,
    engine: Engine,
    sector: u64,
    encrypted_size: u64,
    moved: Region,
    /// The FVE metadata areas: never written, also not where a damaged
    /// volume says its first sectors were moved.
    areas: Vec<Region>,
    zeros: Vec<Region>,
    /// Why the volume is not written (a message id): a suspended volume or
    /// an incomplete conversion.
    refusal: Option<&'static str>,
}

impl fmt::Debug for BitLockerSectors {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BitLockerSectors")
            .field("method", &self.method)
            .field("sector", &self.sector)
            .field("encrypted_size", &self.encrypted_size)
            .field("refusal", &self.refusal)
            .finish_non_exhaustive()
    }
}

fn contains(region: Region, offset: u64) -> bool {
    offset >= region.offset && offset - region.offset < region.len
}

/// Whether `region` and the `len` bytes at `offset` share a byte.
fn overlaps(region: Region, offset: u64, len: u64) -> bool {
    let end = offset.saturating_add(len);
    let region_end = region.offset.saturating_add(region.len);
    len > 0 && region.len > 0 && offset < region_end && region.offset < end
}

/// The rotations of Elephant's diffusers A and B.
const ROTATIONS_A: [u32; 4] = [9, 0, 13, 0];
const ROTATIONS_B: [u32; 4] = [0, 10, 0, 25];
/// The cycles of diffusers A and B.
const CYCLES_A: usize = 5;
const CYCLES_B: usize = 3;

/// Diffuser A of Elephant, decrypting (5 cycles).
fn diffuser_a(words: &mut [u32]) {
    let count = words.len();
    for _ in 0..CYCLES_A {
        for index in 0..count {
            let mixed = words[(index + count - 2) % count]
                ^ words[(index + count - 5) % count].rotate_left(ROTATIONS_A[index % 4]);
            words[index] = words[index].wrapping_add(mixed);
        }
    }
}

/// Diffuser A of Elephant, encrypting: [`diffuser_a`] undone (the same
/// steps backwards, subtracting).
fn diffuser_a_inverse(words: &mut [u32]) {
    let count = words.len();
    for _ in 0..CYCLES_A {
        for index in (0..count).rev() {
            let mixed = words[(index + count - 2) % count]
                ^ words[(index + count - 5) % count].rotate_left(ROTATIONS_A[index % 4]);
            words[index] = words[index].wrapping_sub(mixed);
        }
    }
}

/// Diffuser B of Elephant, decrypting (3 cycles).
fn diffuser_b(words: &mut [u32]) {
    let count = words.len();
    for _ in 0..CYCLES_B {
        for index in 0..count {
            let mixed = words[(index + 2) % count]
                ^ words[(index + 5) % count].rotate_left(ROTATIONS_B[index % 4]);
            words[index] = words[index].wrapping_add(mixed);
        }
    }
}

/// Diffuser B of Elephant, encrypting: [`diffuser_b`] undone.
fn diffuser_b_inverse(words: &mut [u32]) {
    let count = words.len();
    for _ in 0..CYCLES_B {
        for index in (0..count).rev() {
            let mixed = words[(index + 2) % count]
                ^ words[(index + 5) % count].rotate_left(ROTATIONS_B[index % 4]);
            words[index] = words[index].wrapping_sub(mixed);
        }
    }
}

/// Runs `diffuse` over `data` as little-endian 32-bit words (at most
/// [`super::MAX_SECTOR`] bytes, a multiple of 4: checked by the callers),
/// zeroizing the copy.
fn diffuse(data: &mut [u8], steps: impl FnOnce(&mut [u32])) {
    let mut words = Zeroizing::new([0_u32; super::MAX_SECTOR as usize / 4]);
    let words = &mut words[..data.len() / 4];
    for (word, bytes) in words.iter_mut().zip(data.as_chunks::<4>().0) {
        *word = u32::from_le_bytes(*bytes);
    }
    steps(words);
    for (word, bytes) in words.iter().zip(data.as_chunks_mut::<4>().0) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
}

/// XORs `data` with Elephant's sector key of the byte `offset`: the tweak
/// key's AES of the offset, then of the offset with byte 15 set to 0x80.
fn apply_sector_key(tweak: &Aes, offset: u64, data: &mut [u8]) {
    let mut block = Array::<u8, U16>::default();
    block[..8].copy_from_slice(&offset.to_le_bytes());
    let mut key = Zeroizing::new([0_u8; 32]);
    let mut first = block;
    tweak.encrypt(&mut first);
    block[15] = 0x80;
    tweak.encrypt(&mut block);
    key[..16].copy_from_slice(&first);
    key[16..].copy_from_slice(&block);
    first.as_mut_slice().zeroize();
    block.as_mut_slice().zeroize();
    for (index, byte) in data.iter_mut().enumerate() {
        *byte ^= key[index % 32];
    }
}

/// The AES-CBC IV of the byte `offset`: AES of the offset with the FVEK.
fn cbc_iv(aes: &Aes, offset: u64) -> Array<u8, U16> {
    let mut iv = Array::<u8, U16>::default();
    iv[..8].copy_from_slice(&offset.to_le_bytes());
    aes.encrypt(&mut iv);
    iv
}

/// Whether a sector of `len` bytes can go through the Elephant diffuser.
fn diffusable(len: usize) -> bool {
    len.is_multiple_of(4) && len <= super::MAX_SECTOR as usize
}

impl SectorCipher for BitLockerSectors {
    fn decrypt(&self, sector: u64, data: &mut [u8]) {
        match &self.engine {
            Engine::Xts(xts) => xts.decrypt(sector, data),
            Engine::Cbc(keys) => {
                let (aes, elephant) = &**keys;
                let offset = sector.wrapping_mul(self.sector);
                aes.cbc_decrypt(&cbc_iv(aes, offset), data);
                let Some(tweak) = elephant else {
                    return;
                };
                // Sectors are at most MAX_SECTOR bytes (Decryption::is_valid).
                if !diffusable(data.len()) {
                    return;
                }
                diffuse(data, |words| {
                    diffuser_b(words);
                    diffuser_a(words);
                });
                apply_sector_key(tweak, offset, data);
            }
        }
    }

    fn can_encrypt(&self) -> bool {
        match &self.engine {
            Engine::Xts(xts) => xts.can_encrypt(),
            Engine::Cbc(_) => true,
        }
    }

    fn encrypt(&self, sector: u64, data: &mut [u8]) -> bool {
        // Whole AES blocks of a sector only: anything else is refused
        // rather than written half encrypted.
        if data.is_empty() || !data.len().is_multiple_of(16) || !diffusable(data.len()) {
            return false;
        }
        match &self.engine {
            Engine::Xts(xts) => xts.encrypt(sector, data),
            Engine::Cbc(keys) => {
                let (aes, elephant) = &**keys;
                let offset = sector.wrapping_mul(self.sector);
                // Decrypting backwards: the sector key, diffuser A, then B.
                if let Some(tweak) = elephant {
                    apply_sector_key(tweak, offset, data);
                    diffuse(data, |words| {
                        diffuser_a_inverse(words);
                        diffuser_b_inverse(words);
                    });
                }
                aes.cbc_encrypt(&cbc_iv(aes, offset), data);
                true
            }
        }
    }

    fn write_refusal(&self) -> Option<&'static str> {
        self.refusal
    }

    fn range_refusal(&self, offset: u64, len: u64) -> Option<&'static str> {
        if len == 0 {
            return None;
        }
        let Some(end) = offset.checked_add(len) else {
            return Some(METADATA_WRITE_MESSAGE);
        };
        if self
            .zeros
            .iter()
            .any(|region| overlaps(*region, offset, len))
        {
            return Some(METADATA_WRITE_MESSAGE);
        }
        // Where the bytes are stored: the first sectors where they were
        // moved, the rest in place. None of it in a metadata area (a damaged
        // volume may say its first sectors were moved there), all of it
        // encrypted.
        let mut stored = Vec::with_capacity(2);
        if offset < self.moved.len {
            let start = self.moved.offset.checked_add(offset);
            let stop = self.moved.offset.checked_add(end.min(self.moved.len));
            let (Some(start), Some(stop)) = (start, stop) else {
                return Some(METADATA_WRITE_MESSAGE);
            };
            stored.push((start, stop));
        }
        if end > self.moved.len {
            stored.push((offset.max(self.moved.len), end));
        }
        for (start, stop) in stored {
            if self
                .areas
                .iter()
                .any(|area| overlaps(*area, start, stop - start))
            {
                return Some(METADATA_WRITE_MESSAGE);
            }
            if stop > self.encrypted_size {
                return Some(PLAIN_WRITE_MESSAGE);
            }
        }
        None
    }

    fn moves_sectors(&self) -> bool {
        true
    }

    fn placement(&self, offset: u64) -> Placement {
        if self.zeros.iter().any(|region| contains(*region, offset)) {
            return Placement::Zero;
        }
        let at = if offset < self.moved.len {
            self.moved.offset + offset
        } else {
            offset
        };
        if at >= self.encrypted_size {
            Placement::Plain(at)
        } else {
            Placement::Encrypted(at)
        }
    }
}

#[cfg(test)]
#[path = "bitlocker_tests.rs"]
mod tests;

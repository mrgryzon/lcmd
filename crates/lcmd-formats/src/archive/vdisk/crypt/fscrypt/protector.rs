//! The metadata of the `fscrypt` tool: `/.fscrypt/policies/<key descriptor>`
//! and `/.fscrypt/protectors/<protector descriptor>`, each one protocol
//! buffer message (`PolicyData`, `ProtectorData` of the tool's
//! `metadata.proto`; field numbers from there, no code of the tool).
//!
//! A passphrase protector (a login or a custom passphrase) derives a 32-byte
//! key from the passphrase with Argon2id (its own salt and costs), which
//! unwraps the protector's key; that key unwraps the policy key, the master
//! key of the folder. Wrapping is the tool's: HKDF-SHA256 (no salt, no info)
//! of the wrapping key gives an AES-256-CTR key and an HMAC-SHA256 key; the
//! HMAC over the IV and the encrypted key is checked (in constant time)
//! before anything is decrypted, so a wrong passphrase is told by the
//! authentication code.
//!
//! The files are hostile input: they are bounded ([`MAX_METADATA`]), the
//! decoder takes the wire types protocol buffers have (groups refused),
//! bounds every length and the number of wrapped keys
//! ([`MAX_WRAPPED_KEYS`]), and checks the sizes of keys, IVs and HMACs
//! before use. Argon2 costs are bounded by [`super::super::KdfLimits`].
use aes::Aes256;
use aes::cipher::consts::U16;
use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{FolderKey, LockedFolder, Policy, hkdf_sha256, v1_descriptor};
use crate::archive::vdisk::crypt::{Kdf, KdfLimits, UnlockError};
use crate::archive::vdisk::{DiskError, invalid};
use crate::i18n::gettext;
use crate::n_;
use crate::vfs::CancelToken;

/// The largest metadata file read.
pub const MAX_METADATA: usize = 64 * 1024;
/// The most wrapped keys a policy may hold.
pub const MAX_WRAPPED_KEYS: usize = 64;
/// The most protectors tried for one policy.
pub const MAX_PROTECTORS: usize = 16;

/// Refused: metadata that cannot be decoded.
pub const METADATA_DAMAGED: &str = n_!("the fscrypt metadata of an encrypted folder is damaged");

/// Refused: a policy whose key only a key file protects.
pub const NO_PASSPHRASE: &str = n_!("no passphrase protects its key");

fn damaged() -> DiskError {
    invalid(METADATA_DAMAGED)
}

/// One field of a message.
enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// A protocol buffer decoder over one message.
struct Fields<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Fields<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn varint(&mut self) -> Result<u64, DiskError> {
        let mut value = 0_u64;
        for shift in (0..70).step_by(7) {
            let byte = *self.data.get(self.at).ok_or_else(damaged)?;
            self.at += 1;
            if shift == 63 && byte > 1 {
                return Err(damaged());
            }
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(damaged())
    }

    /// The next field: its number and value; `None` at the end.
    fn next(&mut self) -> Result<Option<(u64, Value<'a>)>, DiskError> {
        if self.at >= self.data.len() {
            return Ok(None);
        }
        let key = self.varint()?;
        let number = key >> 3;
        if number == 0 {
            return Err(damaged());
        }
        let value = match key & 7 {
            0 => Value::Varint(self.varint()?),
            1 | 5 => {
                let len = if key & 7 == 1 { 8 } else { 4 };
                let end = self.at.checked_add(len).ok_or_else(damaged)?;
                if end > self.data.len() {
                    return Err(damaged());
                }
                self.at = end;
                Value::Fixed
            }
            2 => {
                let len = usize::try_from(self.varint()?).map_err(|_| damaged())?;
                let end = self.at.checked_add(len).ok_or_else(damaged)?;
                let bytes = self.data.get(self.at..end).ok_or_else(damaged)?;
                self.at = end;
                Value::Bytes(bytes)
            }
            // Groups (3, 4) and unknown wire types.
            _ => return Err(damaged()),
        };
        Ok(Some((number, value)))
    }
}

fn bytes<'a>(value: &Value<'a>) -> Result<&'a [u8], DiskError> {
    match value {
        Value::Bytes(bytes) => Ok(bytes),
        _ => Err(damaged()),
    }
}

fn varint(value: &Value<'_>) -> Result<u64, DiskError> {
    match value {
        Value::Varint(value) => Ok(*value),
        _ => Err(damaged()),
    }
}

fn text(value: &Value<'_>) -> Result<String, DiskError> {
    let bytes = bytes(value)?;
    if bytes.len() > 256 {
        return Err(damaged());
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| damaged())
}

/// A key wrapped by the tool: IV, encrypted key, HMAC.
#[derive(Clone, PartialEq, Eq)]
pub struct WrappedKey {
    iv: [u8; 16],
    encrypted: Vec<u8>,
    hmac: [u8; 32],
}

impl std::fmt::Debug for WrappedKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WrappedKey")
            .field("len", &self.encrypted.len())
            .finish_non_exhaustive()
    }
}

impl WrappedKey {
    fn parse(data: &[u8]) -> Result<Self, DiskError> {
        let mut iv = None;
        let mut encrypted = None;
        let mut hmac = None;
        let mut fields = Fields::new(data);
        while let Some((number, value)) = fields.next()? {
            match number {
                1 => iv = Some(<[u8; 16]>::try_from(bytes(&value)?).map_err(|_| damaged())?),
                2 => {
                    let key = bytes(&value)?;
                    // A wrapped protector key is 32 bytes, a policy key 64;
                    // longer ones are hardware-wrapped keys (up to 128).
                    if key.is_empty() || key.len() > 256 {
                        return Err(damaged());
                    }
                    encrypted = Some(key.to_vec());
                }
                3 => hmac = Some(<[u8; 32]>::try_from(bytes(&value)?).map_err(|_| damaged())?),
                _ => {}
            }
        }
        Ok(Self {
            iv: iv.ok_or_else(damaged)?,
            encrypted: encrypted.ok_or_else(damaged)?,
            hmac: hmac.ok_or_else(damaged)?,
        })
    }

    /// The key unwrapped with `wrapping` (32 bytes), or `None` when the
    /// authentication code says `wrapping` is not its key.
    pub fn unwrap_with(&self, wrapping: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if wrapping.len() != 32 {
            return None;
        }
        let mut stretched = Zeroizing::new([0; 64]);
        hkdf_sha256(wrapping, &mut stretched[..]);
        let (encryption, authentication) = stretched.split_at(32);
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(authentication).ok()?;
        mac.update(&self.iv);
        mac.update(&self.encrypted);
        mac.verify_slice(&self.hmac).ok()?;
        let mut key = Zeroizing::new(self.encrypted.clone());
        aes_ctr(encryption, &self.iv, &mut key).ok()?;
        Some(key)
    }
}

/// AES-256-CTR (a 128-bit big-endian counter starting at `iv`) over `data`.
pub(crate) fn aes_ctr(key: &[u8], iv: &[u8; 16], data: &mut [u8]) -> Result<(), DiskError> {
    let aes = Aes256::new_from_slice(key).map_err(|_| damaged())?;
    let mut counter = u128::from_be_bytes(*iv);
    for chunk in data.chunks_mut(16) {
        let mut stream = Array::<u8, U16>::from(counter.to_be_bytes());
        aes.encrypt_block(&mut stream);
        for (byte, key) in chunk.iter_mut().zip(stream.iter()) {
            *byte ^= key;
        }
        stream.fill(0);
        counter = counter.wrapping_add(1);
    }
    Ok(())
}

/// Where a protector's secret comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The user's login passphrase.
    Login,
    /// A passphrase of its own.
    Custom,
    /// A key file.
    RawKey,
    Other(u64),
}

/// A protector of policy keys.
#[derive(Clone, Debug)]
pub struct Protector {
    pub descriptor: String,
    pub source: Source,
    /// The name of a custom protector.
    pub name: String,
    /// The user of a login protector.
    pub uid: i64,
    kdf: Option<Kdf>,
    wrapped: WrappedKey,
}

/// The Argon2id costs of a protector.
fn costs(data: &[u8], salt: Vec<u8>) -> Result<Kdf, DiskError> {
    let (mut time, mut memory, mut parallelism) = (0, 0, 0);
    let mut fields = Fields::new(data);
    while let Some((number, value)) = fields.next()? {
        match number {
            2 => time = varint(&value)?,
            3 => memory = varint(&value)?,
            4 => parallelism = varint(&value)?,
            _ => {}
        }
    }
    // The tool passes the parallelism to Argon2 as 8 bits (older versions
    // stored larger values and truncated them the same way).
    let lanes = u32::from(parallelism.to_le_bytes()[0]);
    let passes = u32::try_from(time).map_err(|_| damaged())?;
    let memory = u32::try_from(memory).map_err(|_| damaged())?;
    if passes == 0 || lanes == 0 || salt.len() < 8 {
        return Err(damaged());
    }
    Ok(Kdf::Argon2 {
        id: true,
        passes,
        // Go's Argon2 raises the memory to 8 KiB per lane.
        memory_kib: memory.max(8 * lanes),
        lanes,
        salt,
    })
}

impl Protector {
    /// Parses a `ProtectorData` message.
    pub fn parse(data: &[u8]) -> Result<Self, DiskError> {
        if data.len() > MAX_METADATA {
            return Err(damaged());
        }
        let mut descriptor = None;
        let mut source = Source::Other(0);
        let mut name = String::new();
        let mut costs_data = None;
        let mut salt = Vec::new();
        let mut uid = 0;
        let mut wrapped = None;
        let mut fields = Fields::new(data);
        while let Some((number, value)) = fields.next()? {
            match number {
                1 => descriptor = Some(text(&value)?),
                2 => {
                    source = match varint(&value)? {
                        1 => Source::Login,
                        2 => Source::Custom,
                        3 => Source::RawKey,
                        other => Source::Other(other),
                    }
                }
                3 => name = text(&value)?,
                4 => costs_data = Some(bytes(&value)?),
                5 => {
                    let found = bytes(&value)?;
                    if found.len() > 1024 {
                        return Err(damaged());
                    }
                    salt = found.to_vec();
                }
                #[allow(clippy::cast_possible_wrap)]
                6 => uid = varint(&value)? as i64,
                7 => wrapped = Some(WrappedKey::parse(bytes(&value)?)?),
                _ => {}
            }
        }
        let kdf = match (source, costs_data) {
            (Source::Login | Source::Custom, Some(data)) => Some(costs(data, salt)?),
            (Source::Login | Source::Custom, None) => return Err(damaged()),
            _ => None,
        };
        Ok(Self {
            descriptor: descriptor.ok_or_else(damaged)?,
            source,
            name,
            uid,
            kdf,
            wrapped: wrapped.ok_or_else(damaged)?,
        })
    }

    /// Whether a passphrase unlocks it (a login or custom protector).
    pub fn takes_passphrase(&self) -> bool {
        self.kdf.is_some()
    }

    /// The protector's key from `passphrase`, or `None` when the passphrase
    /// is not this protector's.
    fn key(
        &self,
        passphrase: &[u8],
        cancel: &CancelToken,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, DiskError> {
        let Some(kdf) = &self.kdf else {
            return Ok(None);
        };
        kdf.check(&KdfLimits {
            argon2_lanes: 255,
            ..KdfLimits::default()
        })?;
        let mut hashed = Zeroizing::new([0; 32]);
        kdf.derive(passphrase, &mut hashed[..], cancel)?;
        let Some(key) = self.wrapped.unwrap_with(&hashed[..]) else {
            return Ok(None);
        };
        // The tool names a protector by its key's v1 descriptor.
        let descriptor = super::hex_text(&v1_descriptor(&key));
        if key.len() != 32 || descriptor != self.descriptor {
            return Err(damaged());
        }
        Ok(Some(key))
    }
}

/// The tool's record of a policy: its key descriptor and its key wrapped by
/// each protector.
#[derive(Clone, Debug)]
pub struct PolicyData {
    pub key_descriptor: String,
    /// The protector descriptor and the wrapped policy key.
    pub wrapped: Vec<(String, WrappedKey)>,
}

impl PolicyData {
    /// Parses a `PolicyData` message.
    pub fn parse(data: &[u8]) -> Result<Self, DiskError> {
        if data.len() > MAX_METADATA {
            return Err(damaged());
        }
        let mut key_descriptor = None;
        let mut wrapped = Vec::new();
        let mut fields = Fields::new(data);
        while let Some((number, value)) = fields.next()? {
            match number {
                1 => key_descriptor = Some(text(&value)?),
                3 => {
                    if wrapped.len() >= MAX_WRAPPED_KEYS {
                        return Err(damaged());
                    }
                    let mut descriptor = None;
                    let mut key = None;
                    let mut inner = Fields::new(bytes(&value)?);
                    while let Some((number, value)) = inner.next()? {
                        match number {
                            1 => descriptor = Some(text(&value)?),
                            2 => key = Some(WrappedKey::parse(bytes(&value)?)?),
                            _ => {}
                        }
                    }
                    wrapped.push((descriptor.ok_or_else(damaged)?, key.ok_or_else(damaged)?));
                }
                _ => {}
            }
        }
        Ok(Self {
            key_descriptor: key_descriptor.ok_or_else(damaged)?,
            wrapped,
        })
    }

    /// The descriptors of the protectors that hold its key.
    pub fn protectors(&self) -> impl Iterator<Item = &str> {
        self.wrapped
            .iter()
            .map(|(descriptor, _)| descriptor.as_str())
    }
}

/// Whether `name` is a descriptor as the tool writes them (lowercase hex of
/// 16 or 32 characters): safe as a file name to look up.
pub fn is_descriptor(name: &str) -> bool {
    matches!(name.len(), 16 | 32)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A folder locked by the `fscrypt` tool: its policy, the tool's record of
/// it and the passphrase protectors on the volume that hold its key.
#[derive(Debug)]
pub struct FscryptLock {
    policy: Policy,
    data: PolicyData,
    protectors: Vec<Protector>,
    digest: [u8; 32],
}

impl FscryptLock {
    /// The lock of `policy` from the policy file `policy_file` and the files
    /// of the protectors it names (`protector_files`, read by the caller).
    /// Fails when the record is not the policy's or names no passphrase
    /// protector among those given.
    pub fn new(
        policy: Policy,
        policy_file: &[u8],
        protector_files: &[Vec<u8>],
    ) -> Result<Self, DiskError> {
        let data = PolicyData::parse(policy_file)?;
        if data.key_descriptor != policy.key.hex() {
            return Err(damaged());
        }
        let mut digest = Sha256::new();
        digest.update(format!("{policy:?}").as_bytes());
        digest.update((policy_file.len() as u64).to_le_bytes());
        digest.update(policy_file);
        let mut protectors = Vec::new();
        for file in protector_files.iter().take(MAX_PROTECTORS) {
            digest.update((file.len() as u64).to_le_bytes());
            digest.update(file);
            let protector = Protector::parse(file)?;
            if protector.takes_passphrase() {
                protectors.push(protector);
            }
        }
        if protectors.is_empty() {
            return Err(super::refusal(gettext(NO_PASSPHRASE), Vec::new()));
        }
        Ok(Self {
            policy,
            data,
            protectors,
            digest: digest.finalize().into(),
        })
    }

    pub fn protectors(&self) -> &[Protector] {
        &self.protectors
    }
}

impl LockedFolder for FscryptLock {
    fn header_digest(&self) -> [u8; 32] {
        self.digest
    }

    fn unlock(&self, password: &[u8], cancel: &CancelToken) -> Result<FolderKey, UnlockError> {
        for (descriptor, wrapped) in &self.data.wrapped {
            let Some(protector) = self
                .protectors
                .iter()
                .find(|protector| protector.descriptor == *descriptor)
            else {
                continue;
            };
            if cancel.is_cancelled() {
                return Err(DiskError::Cancelled.into());
            }
            let Some(key) = protector.key(password, cancel)? else {
                continue;
            };
            // The protector opened: its key must unwrap the policy key.
            let master = wrapped.unwrap_with(&key).ok_or_else(damaged)?;
            return Ok(FolderKey::new(self.policy, &master)?);
        }
        Err(UnlockError::WrongPassword)
    }
}

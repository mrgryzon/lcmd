//! The keys of files encrypted with Windows' Encrypting File System (EFS, on
//! NTFS volumes; the volume side is [`crate::archive::vdisk::ntfs`]'s
//! `efs` module): the certificates the user gives ([`Certificate`], loaded
//! from a PKCS #12 file with [`load_pkcs12`]), the session's keyring
//! ([`Certificates`]), and the file encryption key ([`Fek`]) that one of
//! them unwraps and that decrypts the file's data.
//!
//! The format follows ntfs-3g's `ntfsdecrypt` and Microsoft's `CryptoAPI`
//! documentation (algorithm ids, key blobs), read to learn the format; no
//! code is taken from them:
//!
//! - every user (and recovery agent) a file is encrypted for has a field in
//!   the file's `$EFS` stream with the SHA-1 thumbprint of their certificate
//!   and the file encryption key encrypted with the certificate's RSA key
//!   (PKCS #1 v1.5), stored byte-reversed (little-endian, as `CryptoAPI`
//!   writes numbers);
//! - the decrypted key is a blob: the key length (u32), its entropy in bits
//!   (u32), the algorithm id (u32: `CALG_AES_256` 0x6610, `CALG_3DES`
//!   0x6603, `CALG_DESX` 0x6604), 4 reserved bytes, then the key;
//! - the data is encrypted in blocks of 512 bytes, each in CBC mode on its
//!   own with an IV made from the block's offset in the stream: AES-256 uses
//!   the two little-endian 64-bit halves 0x5816657BE9161312 + offset and
//!   0x1989ADBE44918961 + offset, 3DES and DESX 0x169119629891AD13 + offset;
//! - DESX keys come from the 16-byte key with MD5: the DES key is the XOR of
//!   the halves of MD5(key, "Dan Simon  \0") (as 32-bit words: bytes 0–3 with
//!   4–7, 8–11 with 12–15), the whitening `XORed` into the stored block before
//!   DES the first half of MD5(key, "Scott Field\0") and the one `XORed` into
//!   the result the second half; Windows' DESX runs DES forwards to decrypt.
//!
//! # Security
//!
//! Private keys live in `rsa`'s key type (zeroized when dropped, decryption
//! blinded and constant-time: the `rsa` 0.10 series fixes RUSTSEC-2023-0071),
//! file keys in cipher key schedules and [`Zeroizing`] buffers. Certificates
//! are kept in memory only, in the [`Certificates`] of the archive file
//! system, until the program ends or the user forgets the archive passwords.
//! PKCS #12 files are hostile input: [`load_pkcs12`] bounds the file, the
//! nesting, the counts and the key derivation cost.
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use aes::Aes256;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use des::{Des, TdesEde3};
use md5::{Digest, Md5};
use rsa::traits::PublicKeyParts;
use zeroize::Zeroizing;

use crate::i18n::{Fill, gettext};
use crate::n_;

mod pkcs12;

pub use pkcs12::{MAX_PKCS12_BYTES, load_pkcs12};

/// The size of the blocks EFS encrypts one by one.
pub const EFS_BLOCK: usize = 512;
/// The most certificates a [`Certificates`] keeps.
pub const MAX_CERTIFICATES: usize = 32;
/// The most file keys kept unwrapped.
const MAX_UNWRAPPED: usize = 4096;
/// `CALG_3DES`, `CALG_DESX`, `CALG_AES_256` (`CryptoAPI` algorithm ids).
pub const CALG_3DES: u32 = 0x6603;
pub const CALG_DESX: u32 = 0x6604;
pub const CALG_AES_256: u32 = 0x6610;
/// The IV bases of the 512-byte blocks (see the module documentation).
const AES_IV: [u64; 2] = [0x5816_657B_E916_1312, 0x1989_ADBE_4491_8961];
const DES_IV: u64 = 0x1691_1962_9891_AD13;

/// Why a certificate file cannot be used (a message id: [`CertificateError`]
/// displays it translated).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateError {
    /// The password does not open the file (its integrity check fails).
    WrongPassword,
    /// The file holds no RSA private key together with its certificate.
    NoKey,
    /// The file uses something lcmd does not read (named).
    Unsupported(&'static str),
    /// The file is damaged or not a PKCS #12 file.
    Invalid(&'static str),
    /// Opening the file was cancelled.
    Cancelled,
}

impl fmt::Display for CertificateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::WrongPassword => gettext("Wrong password"),
            Self::NoKey => gettext(
                "This file holds no certificate with its private key (export the certificate with its private key)",
            ),
            Self::Unsupported(reason) => gettext(reason),
            Self::Invalid(reason) => {
                // Translators: a certificate file (.pfx, .p12) cannot be
                // read; {reason} says what is wrong with it.
                gettext("This is not a readable certificate file ({reason})")
                    .fill(&[("reason", &gettext(reason))])
            }
            Self::Cancelled => gettext("operation cancelled"),
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for CertificateError {}

/// The certificate of a user (or recovery agent) with its RSA private key,
/// as the user gave it to open their EFS files.
pub struct Certificate {
    key: rsa::PrivateKey,
    /// The SHA-1 of the certificate (DER), which EFS names it by.
    thumbprint: [u8; 20],
    /// Who the certificate is for (its subject's common name), if it says.
    name: Option<String>,
}

impl fmt::Debug for Certificate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Certificate")
            .field("thumbprint", &hex(&self.thumbprint))
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
        text
    })
}

impl Certificate {
    pub(crate) fn new(key: rsa::PrivateKey, thumbprint: [u8; 20], name: Option<String>) -> Self {
        Self {
            key,
            thumbprint,
            name,
        }
    }

    /// The SHA-1 thumbprint of the certificate.
    pub fn thumbprint(&self) -> &[u8; 20] {
        &self.thumbprint
    }

    /// Who the certificate is for, if it says (its subject's common name).
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The file encryption key `encrypted` holds (an encrypted key of a field
    /// of an `$EFS` stream, byte-reversed as stored), or `None` when this
    /// certificate's key does not decrypt it to a valid key blob.
    pub fn decrypt_key(&self, encrypted: &[u8]) -> Result<Fek, FekError> {
        if encrypted.len() != self.key.size() {
            return Err(FekError::Damaged);
        }
        let mut big_endian = Zeroizing::new(encrypted.to_vec());
        big_endian.reverse();
        // PKCS #1 v1.5 with implicit rejection: a key that does not fit
        // gives random bytes, which the blob's checks refuse.
        let blob = Zeroizing::new(
            self.key
                .decrypt(rsa::Pkcs1v15Encrypt, &big_endian)
                .map_err(|_| FekError::Damaged)?,
        );
        Fek::parse(&blob)
    }
}

/// Why a file encryption key cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FekError {
    /// The key blob is not valid (damage, or a certificate whose
    /// thumbprint matches but whose key does not).
    Damaged,
    /// The key is for an algorithm lcmd does not decrypt (its `CryptoAPI` id).
    Unsupported(u32),
}

/// The certificates the user gave in this session (in memory only), by
/// thumbprint: bounded, cleared when the user forgets the archive passwords.
#[derive(Default)]
pub struct Certificates {
    list: Mutex<Vec<Arc<Certificate>>>,
    /// File keys unwrapped with them, by the encrypted key (a file opened
    /// again, by Unpack or the viewer, needs no second RSA decryption);
    /// cleared with them.
    unwrapped: Mutex<HashMap<Vec<u8>, Arc<Fek>>>,
}

impl fmt::Debug for Certificates {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Certificates")
            .field("count", &self.len())
            .finish()
    }
}

impl Certificates {
    /// Adds `certificates` (one with the thumbprint of a kept one replaces
    /// it); the oldest are dropped past [`MAX_CERTIFICATES`].
    pub fn add(&self, certificates: Vec<Certificate>) {
        if let Ok(mut list) = self.list.lock() {
            for certificate in certificates {
                list.retain(|kept| kept.thumbprint != certificate.thumbprint);
                list.push(Arc::new(certificate));
            }
            let excess = list.len().saturating_sub(MAX_CERTIFICATES);
            list.drain(..excess);
        }
    }

    /// The certificate whose thumbprint is `thumbprint`.
    pub fn find(&self, thumbprint: &[u8]) -> Option<Arc<Certificate>> {
        let list = self.list.lock().ok()?;
        list.iter()
            .find(|certificate| certificate.thumbprint[..] == *thumbprint)
            .cloned()
    }

    pub fn len(&self) -> usize {
        self.list.lock().map_or(0, |list| list.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        if let Ok(mut list) = self.list.lock() {
            list.clear();
        }
        if let Ok(mut unwrapped) = self.unwrapped.lock() {
            unwrapped.clear();
        }
    }

    /// The file key that the encrypted key `encrypted` (of a field for the
    /// certificate `certificate`) holds, unwrapped once and then kept.
    pub fn unwrap_key(
        &self,
        certificate: &Certificate,
        encrypted: &[u8],
    ) -> Result<Arc<Fek>, FekError> {
        if let Some(fek) = self
            .unwrapped
            .lock()
            .ok()
            .and_then(|unwrapped| unwrapped.get(encrypted).cloned())
        {
            return Ok(fek);
        }
        let fek = Arc::new(certificate.decrypt_key(encrypted)?);
        if let Ok(mut unwrapped) = self.unwrapped.lock() {
            if unwrapped.len() >= MAX_UNWRAPPED {
                unwrapped.clear();
            }
            unwrapped.insert(encrypted.to_vec(), fek.clone());
        }
        Ok(fek)
    }
}

/// The block cipher of a file encryption key.
enum FekCipher {
    Aes(Box<Aes256>),
    Tdes(Box<TdesEde3>),
    DesX {
        des: Box<Des>,
        /// `XORed` into the stored block before DES.
        before: Zeroizing<[u8; 8]>,
        /// `XORed` into the result of DES.
        after: Zeroizing<[u8; 8]>,
    },
}

/// The file encryption key (FEK) of an EFS file: decrypts its streams one
/// 512-byte block at a time ([`Fek::decrypt_block`]).
pub struct Fek {
    cipher: FekCipher,
}

impl fmt::Debug for Fek {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Fek")
            .field("algorithm", &self.algorithm())
            .finish_non_exhaustive()
    }
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..at.checked_add(4)?)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
}

/// An 8-byte key (DES, or a DESX whitening), wiped when dropped.
type Key8 = Zeroizing<[u8; 8]>;

/// The DES key and the whitening of DESX made from the 16-byte `key`.
fn desx_keys(key: &[u8]) -> (Key8, Key8, Key8) {
    let digest = |salt: &[u8]| {
        let mut hasher = Md5::new();
        hasher.update(key);
        hasher.update(salt);
        Zeroizing::new(<[u8; 16]>::from(hasher.finalize()))
    };
    let first = digest(b"Dan Simon  \0");
    let second = digest(b"Scott Field\0");
    let mut des = Zeroizing::new([0_u8; 8]);
    for index in 0..4 {
        des[index] = first[index] ^ first[index + 4];
        des[index + 4] = first[index + 8] ^ first[index + 12];
    }
    let mut before = Zeroizing::new([0_u8; 8]);
    let mut after = Zeroizing::new([0_u8; 8]);
    before.copy_from_slice(&second[..8]);
    after.copy_from_slice(&second[8..]);
    (des, before, after)
}

impl Fek {
    /// The key of the decrypted key blob `blob` (see the module
    /// documentation).
    pub fn parse(blob: &[u8]) -> Result<Self, FekError> {
        let (Some(length), Some(algorithm)) = (le32(blob, 0), le32(blob, 8)) else {
            return Err(FekError::Damaged);
        };
        let wanted = match algorithm {
            CALG_AES_256 => 32,
            CALG_3DES => 24,
            CALG_DESX => 16,
            // Other block ciphers of CryptoAPI (class data encryption,
            // type block: 0x66xx) are named; any other id is damage (or
            // the random bytes of a key that does not fit).
            other if other & 0xFFFF_FF00 == 0x6600 => return Err(FekError::Unsupported(other)),
            _ => return Err(FekError::Damaged),
        };
        // As ntfsdecrypt: the blob may be longer than the key it holds.
        let key = usize::try_from(length)
            .ok()
            .filter(|&length| length == wanted)
            .and_then(|length| blob.get(16..16 + length))
            .ok_or(FekError::Damaged)?;
        let cipher = match algorithm {
            CALG_AES_256 => FekCipher::Aes(Box::new(
                Aes256::new_from_slice(key).map_err(|_| FekError::Damaged)?,
            )),
            CALG_3DES => FekCipher::Tdes(Box::new(
                TdesEde3::new_from_slice(key).map_err(|_| FekError::Damaged)?,
            )),
            _ => {
                let (des, before, after) = desx_keys(key);
                FekCipher::DesX {
                    des: Box::new(Des::new_from_slice(&des[..]).map_err(|_| FekError::Damaged)?),
                    before,
                    after,
                }
            }
        };
        Ok(Self { cipher })
    }

    /// The algorithm's name, for messages.
    pub fn algorithm(&self) -> &'static str {
        match self.cipher {
            FekCipher::Aes(_) => "AES-256",
            FekCipher::Tdes(_) => "3DES",
            FekCipher::DesX { .. } => "DESX",
        }
    }

    /// The IV of the block at `offset` of a stream.
    fn iv(&self, offset: u64) -> [u8; 16] {
        let mut iv = [0_u8; 16];
        if let FekCipher::Aes(_) = self.cipher {
            iv[..8].copy_from_slice(&AES_IV[0].wrapping_add(offset).to_le_bytes());
            iv[8..].copy_from_slice(&AES_IV[1].wrapping_add(offset).to_le_bytes());
        } else {
            iv[..8].copy_from_slice(&DES_IV.wrapping_add(offset).to_le_bytes());
        }
        iv
    }

    /// Decrypts in place the 512-byte block `block` that lies at `offset`
    /// (a multiple of 512) of a stream.
    pub fn decrypt_block(&self, offset: u64, block: &mut [u8; EFS_BLOCK]) {
        let iv = self.iv(offset);
        match &self.cipher {
            FekCipher::Aes(aes) => cbc_decrypt::<16>(block, &iv, |chunk| {
                let mut array = Array::from(*chunk);
                aes.decrypt_block(&mut array);
                *chunk = array.into();
            }),
            FekCipher::Tdes(tdes) => cbc_decrypt::<8>(block, &iv, |chunk| {
                let mut array = Array::from(*chunk);
                tdes.decrypt_block(&mut array);
                *chunk = array.into();
            }),
            FekCipher::DesX { des, before, after } => cbc_decrypt::<8>(block, &iv, |chunk| {
                for (byte, white) in chunk.iter_mut().zip(before.iter()) {
                    *byte ^= white;
                }
                let mut array = Array::from(*chunk);
                des.encrypt_block(&mut array);
                *chunk = array.into();
                for (byte, white) in chunk.iter_mut().zip(after.iter()) {
                    *byte ^= white;
                }
            }),
        }
    }

    /// Encrypts in place the block `block` at `offset` (the inverse of
    /// [`Fek::decrypt_block`]; for the tests).
    #[cfg(test)]
    pub fn encrypt_block(&self, offset: u64, block: &mut [u8; EFS_BLOCK]) {
        let iv = self.iv(offset);
        match &self.cipher {
            FekCipher::Aes(aes) => cbc_encrypt::<16>(block, &iv, |chunk| {
                let mut array = Array::from(*chunk);
                aes.encrypt_block(&mut array);
                *chunk = array.into();
            }),
            FekCipher::Tdes(tdes) => cbc_encrypt::<8>(block, &iv, |chunk| {
                let mut array = Array::from(*chunk);
                tdes.encrypt_block(&mut array);
                *chunk = array.into();
            }),
            FekCipher::DesX { des, before, after } => cbc_encrypt::<8>(block, &iv, |chunk| {
                for (byte, white) in chunk.iter_mut().zip(after.iter()) {
                    *byte ^= white;
                }
                let mut array = Array::from(*chunk);
                des.decrypt_block(&mut array);
                *chunk = array.into();
                for (byte, white) in chunk.iter_mut().zip(before.iter()) {
                    *byte ^= white;
                }
            }),
        }
    }
}

/// CBC decryption in place of `data` (whole `N`-byte blocks) with the IV
/// `iv` (its first `N` bytes) and the block decryption `decrypt`; from the
/// last block back, so each block's predecessor is still stored.
fn cbc_decrypt<const N: usize>(data: &mut [u8], iv: &[u8; 16], decrypt: impl Fn(&mut [u8; N])) {
    let count = data.len() / N;
    for index in (0..count).rev() {
        let (before, rest) = data.split_at_mut(index * N);
        let Some(chunk) = rest
            .get_mut(..N)
            .and_then(|chunk| <&mut [u8; N]>::try_from(chunk).ok())
        else {
            return;
        };
        decrypt(chunk);
        let previous = before
            .get(before.len().saturating_sub(N)..)
            .filter(|_| index > 0);
        let previous = previous.unwrap_or(&iv[..N]);
        for (byte, chain) in chunk.iter_mut().zip(previous) {
            *byte ^= chain;
        }
    }
}

/// CBC encryption in place (the inverse of [`cbc_decrypt`]; for the tests).
#[cfg(test)]
fn cbc_encrypt<const N: usize>(data: &mut [u8], iv: &[u8; 16], encrypt: impl Fn(&mut [u8; N])) {
    let mut chain = [0_u8; N];
    chain.copy_from_slice(&iv[..N]);
    for block in data.as_chunks_mut::<N>().0 {
        for (byte, link) in block.iter_mut().zip(chain) {
            *byte ^= link;
        }
        encrypt(block);
        chain = *block;
    }
}

/// The modulus of `key` (to pair a key with its certificate).
pub(crate) fn modulus(key: &rsa::PrivateKey) -> Vec<u8> {
    key.n_bytes()
        .iter()
        .copied()
        .skip_while(|&byte| byte == 0)
        .collect()
}

/// The message of an EFS file key for the `CryptoAPI` algorithm `id` that
/// lcmd does not decrypt (translated).
pub fn unsupported_algorithm(id: u32) -> String {
    // Translators: {id} is a number naming an encryption algorithm (such as
    // 0x6601 for DES).
    gettext("NTFS encrypted (EFS) files of the algorithm {id} are not supported")
        .fill(&[("id", &format!("{id:#06x}"))])
}

/// The message of a damaged `$EFS` stream or key (a message id).
pub const DAMAGED_EFS: &str = n_!("the key of an NTFS encrypted (EFS) file is damaged");

#[cfg(test)]
mod tests;

//! PKCS #12 files (`.pfx`, `.p12`; RFC 7292), as `certutil -exportPFX`,
//! the Windows certificate export wizard and OpenSSL write them: the RSA
//! private keys and the certificates they hold, decrypted with the file's
//! password.
//!
//! Read: the password-integrity mode (an HMAC with SHA-1, SHA-256, SHA-384
//! or SHA-512 over the contents, keyed by the PKCS #12 key derivation), the
//! contents in plain `data` or `encryptedData` safes, key bags, shrouded key
//! bags, certificate bags (X.509) and nested safe contents bags. Encryption:
//! `pbeWithSHAAnd3-KeyTripleDES-CBC` and `pbeWithSHAAnd2-KeyTripleDES-CBC`
//! (RFC 7292 appendix C, the key and IV from the PKCS #12 key derivation
//! with SHA-1) and PBES2 (RFC 8018: PBKDF2 with HMAC-SHA-1, -SHA-256 or
//! -SHA-512, then AES-128, -192 or -256 or 3DES in CBC mode). Refused,
//! naming the reason: the public-key modes (signed or enveloped contents),
//! RC2 and RC4 (old exports), PBMAC1. A safe encrypted with a refused
//! algorithm is left out (its certificates or keys are then missing).
//!
//! The encoding is BER: definite and indefinite lengths and constructed
//! octet strings are read (Windows writes some of these), nesting and
//! sizes bounded; the private key itself must then be DER (PKCS #8), as
//! every writer makes it.
use std::borrow::Cow;

use aes::cipher::{Array, BlockCipherDecrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use des::TdesEde3;
use hmac::digest::block_api::EagerHash;
use hmac::{Hmac, Mac};
use rsa::pkcs8::DecodePrivateKey;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};
use zeroize::Zeroizing;

use super::{Certificate, CertificateError, cbc_decrypt, modulus};
use crate::archive::vdisk::crypt::kdf::{self, Hash};
use crate::n_;
use crate::vfs::CancelToken;

/// The largest certificate file read.
pub const MAX_PKCS12_BYTES: usize = 1 << 20;
/// The deepest nesting of BER values.
const MAX_DEPTH: usize = 24;
/// The most bags (of every safe together) read.
const MAX_BAGS: usize = 256;
/// The most rounds of a key derivation (PKCS #12 or PBKDF2).
const MAX_ITERATIONS: u32 = 1 << 22;
/// The most rounds of every key derivation of the safes and keys of one
/// file together (each may take `MAX_ITERATIONS`, and a file may hold many):
/// a few seconds at most.
const MAX_TOTAL_ITERATIONS: u64 = 1 << 24;
/// Rounds between two looks at the cancel token.
const CANCEL_EVERY: u32 = 4096;
/// The longest salt read.
const MAX_SALT: usize = 1024;
/// The longest common name kept.
const MAX_NAME: usize = 256;

// Object identifiers, as their encoded contents.
const DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x01];
const SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02];
const ENVELOPED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x03];
const ENCRYPTED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x06];
const KEY_BAG: &[u8] = &[
    0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x0C, 0x0A, 0x01, 0x01,
];
const SHROUDED_KEY_BAG: &[u8] = &[
    0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x0C, 0x0A, 0x01, 0x02,
];
const CERT_BAG: &[u8] = &[
    0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x0C, 0x0A, 0x01, 0x03,
];
const SAFE_CONTENTS_BAG: &[u8] = &[
    0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x0C, 0x0A, 0x01, 0x06,
];
const X509_CERTIFICATE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x16, 0x01];
/// `pbeWithSHAAnd…` (1.2.840.113549.1.12.1.n): the prefix, then n.
const PKCS12_PBE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x0C, 0x01];
const PBE_3DES_3KEY: u8 = 3;
const PBE_3DES_2KEY: u8 = 4;
const PBES2: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0D];
const PBKDF2: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0C];
const PBMAC1: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0E];
const HMAC_SHA1: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x02, 0x07];
const HMAC_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x02, 0x09];
const HMAC_SHA512: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x02, 0x0B];
const AES128_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x02];
const AES192_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x16];
const AES256_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2A];
const DES_EDE3_CBC: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x03, 0x07];
const SHA1: &[u8] = &[0x2B, 0x0E, 0x03, 0x02, 0x1A];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];

// Universal tags.
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const OID: u8 = 0x06;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
/// `[0]` constructed (explicit tagging) and primitive (implicit).
const CONTEXT_0: u8 = 0xA0;
const CONTEXT_0_PRIMITIVE: u8 = 0x80;
/// The constructed form of a string type.
const CONSTRUCTED: u8 = 0x20;

/// Damaged or not PKCS #12 (a message id).
const DAMAGED: &str = n_!("its structure is damaged");
const TOO_LARGE: &str = n_!("it is too large");
const UNSUPPORTED_MODE: &str =
    n_!("Certificate files protected with a public key instead of a password are not supported");
const UNSUPPORTED_CIPHER: &str = n_!(
    "This certificate file is protected with an algorithm lcmd does not support (RC2 or RC4); export it again with AES-256 or 3DES"
);
const UNSUPPORTED_MAC: &str =
    n_!("The integrity check of this certificate file uses an algorithm lcmd does not support");
const TOO_COSTLY: &str =
    n_!("Opening this certificate file would take too long (its key derivation cost is too high)");
const NOT_RSA: &str = n_!("Only certificates with RSA keys open EFS files");

fn damaged() -> CertificateError {
    CertificateError::Invalid(DAMAGED)
}

/// One BER value: its tag and its contents (without the end-of-contents
/// marker of an indefinite length).
#[derive(Clone, Copy, Debug)]
struct Tlv<'a> {
    tag: u8,
    content: &'a [u8],
    depth: usize,
}

/// The value at the start of `data` (at nesting `depth`) and what follows.
fn read(data: &[u8], depth: usize) -> Result<(Tlv<'_>, &[u8]), CertificateError> {
    if depth > MAX_DEPTH {
        return Err(damaged());
    }
    let (&tag, rest) = data.split_first().ok_or_else(damaged)?;
    // Tag numbers above 30 take more bytes: no PKCS #12 structure has one.
    if tag & 0x1F == 0x1F {
        return Err(damaged());
    }
    let (&first, rest) = rest.split_first().ok_or_else(damaged)?;
    if first == 0x80 {
        // Indefinite length (constructed only): the contents end with two
        // zero bytes after the last value inside.
        if tag & CONSTRUCTED == 0 {
            return Err(damaged());
        }
        let mut inside = rest;
        loop {
            if inside.starts_with(&[0, 0]) {
                let used = rest.len() - inside.len();
                let tlv = Tlv {
                    tag,
                    content: &rest[..used],
                    depth,
                };
                return Ok((tlv, &inside[2..]));
            }
            let (_, after) = read(inside, depth + 1)?;
            inside = after;
        }
    }
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > 4 {
            return Err(damaged());
        }
        let bytes = rest.get(..count).ok_or_else(damaged)?;
        let length = bytes
            .iter()
            .fold(0_usize, |length, &byte| (length << 8) | usize::from(byte));
        (length, &rest[count..])
    };
    if length > rest.len() {
        return Err(damaged());
    }
    let (content, rest) = rest.split_at(length);
    Ok((
        Tlv {
            tag,
            content,
            depth,
        },
        rest,
    ))
}

/// The single value that `data` holds (nothing may follow it).
fn whole(data: &[u8], depth: usize) -> Result<Tlv<'_>, CertificateError> {
    let (tlv, rest) = read(data, depth)?;
    if !rest.is_empty() {
        return Err(damaged());
    }
    Ok(tlv)
}

impl<'a> Tlv<'a> {
    /// This value, which must have the tag `tag`.
    fn tagged(self, tag: u8) -> Result<Self, CertificateError> {
        if self.tag == tag {
            Ok(self)
        } else {
            Err(damaged())
        }
    }

    /// The values inside (of a constructed value).
    fn items(self) -> Result<Vec<Tlv<'a>>, CertificateError> {
        if self.tag & CONSTRUCTED == 0 {
            return Err(damaged());
        }
        let mut items = Vec::new();
        let mut rest = self.content;
        while !rest.is_empty() {
            if items.len() >= MAX_BAGS * 4 {
                return Err(damaged());
            }
            let (item, after) = read(rest, self.depth + 1)?;
            items.push(item);
            rest = after;
        }
        Ok(items)
    }

    /// The bytes of an octet string (primitive, or constructed of pieces),
    /// read as `tag` (an implicitly tagged one has its own tag).
    fn octets(self, tag: u8) -> Result<Cow<'a, [u8]>, CertificateError> {
        if self.tag == tag {
            return Ok(Cow::Borrowed(self.content));
        }
        if self.tag != tag | CONSTRUCTED {
            return Err(damaged());
        }
        let mut joined = Vec::new();
        for piece in self.items()? {
            let piece = piece.octets(OCTET_STRING)?;
            if joined.len() + piece.len() > MAX_PKCS12_BYTES {
                return Err(CertificateError::Invalid(TOO_LARGE));
            }
            joined.extend_from_slice(&piece);
        }
        Ok(Cow::Owned(joined))
    }

    /// The contents of an object identifier.
    fn oid(self) -> Result<&'a [u8], CertificateError> {
        Ok(self.tagged(OID)?.content)
    }

    /// A non-negative integer of at most 32 bits.
    fn small(self) -> Result<u32, CertificateError> {
        let content = self.tagged(INTEGER)?.content;
        let (&first, _) = content.split_first().ok_or_else(damaged)?;
        if first & 0x80 != 0 {
            return Err(damaged());
        }
        let digits = content
            .iter()
            .skip_while(|&&byte| byte == 0)
            .collect::<Vec<_>>();
        if digits.len() > 4 {
            return Err(damaged());
        }
        Ok(digits
            .iter()
            .fold(0_u32, |value, &&byte| (value << 8) | u32::from(byte)))
    }

    /// The value inside an explicit `[0]` tag.
    fn explicit(self) -> Result<Tlv<'a>, CertificateError> {
        let inner = self.tagged(CONTEXT_0)?.items()?;
        match inner.as_slice() {
            [value] => Ok(*value),
            _ => Err(damaged()),
        }
    }
}

/// The password as the PKCS #12 key derivation takes it: a `BMPString`
/// (UTF-16 big-endian) with a terminating NUL.
fn bmp_password(password: &str) -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(password.len() * 2 + 2));
    for unit in password.encode_utf16().chain([0]) {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    bytes
}

/// The key derivation of RFC 7292 appendix B.2 with the hash `D` (whose
/// block is `block` bytes): `out.len()` bytes for the purpose `id` (1: key,
/// 2: IV, 3: MAC key).
fn pkcs12_kdf<D: Digest>(
    block: usize,
    password: &[u8],
    salt: &[u8],
    id: u8,
    iterations: u32,
    out: &mut [u8],
    cancel: &CancelToken,
) -> Result<(), CertificateError> {
    if iterations == 0 || iterations > MAX_ITERATIONS {
        return Err(CertificateError::Unsupported(TOO_COSTLY));
    }
    if salt.len() > MAX_SALT {
        return Err(damaged());
    }
    let stretch = |data: &[u8]| -> Zeroizing<Vec<u8>> {
        let len = data.len().div_ceil(block) * block;
        Zeroizing::new(data.iter().copied().cycle().take(len).collect())
    };
    let mut input = stretch(salt);
    input.extend_from_slice(&stretch(password));
    let diversifier = vec![id; block];
    let size = <D as Digest>::output_size();
    let total = out.len();
    for (index, chunk) in out.chunks_mut(size).enumerate() {
        let mut hasher = D::new();
        hasher.update(&diversifier);
        hasher.update(&input);
        let mut digest = Zeroizing::new(hasher.finalize().to_vec());
        for round in 1..iterations {
            if round % CANCEL_EVERY == 0 && cancel.is_cancelled() {
                return Err(CertificateError::Cancelled);
            }
            let next = D::digest(&digest[..]);
            digest.copy_from_slice(&next);
        }
        chunk.copy_from_slice(&digest[..chunk.len()]);
        if (index + 1) * size >= total {
            break;
        }
        // I_j = (I_j + B + 1) mod 2^(8·block), B the digest repeated.
        let adder: Zeroizing<Vec<u8>> =
            Zeroizing::new(digest.iter().copied().cycle().take(block).collect());
        for part in input.chunks_mut(block) {
            let mut carry = 1_u16;
            for (byte, add) in part.iter_mut().zip(adder.iter()).rev() {
                let sum = u16::from(*byte) + u16::from(*add) + carry;
                *byte = sum.to_le_bytes()[0];
                carry = sum >> 8;
            }
        }
    }
    Ok(())
}

/// Checks the MAC of `contents` given by `mac_data` (a `MacData`) with
/// `password`: `false` when it does not match.
fn mac_matches(
    mac_data: Tlv<'_>,
    contents: &[u8],
    password: &[u8],
    cancel: &CancelToken,
) -> Result<bool, CertificateError> {
    let items = mac_data.tagged(SEQUENCE)?.items()?;
    let (digest_info, salt, iterations) = match items.as_slice() {
        [digest_info, salt] => (*digest_info, *salt, 1),
        [digest_info, salt, iterations] => (*digest_info, *salt, iterations.small()?),
        _ => return Err(damaged()),
    };
    let salt = salt.octets(OCTET_STRING)?;
    let parts = digest_info.tagged(SEQUENCE)?.items()?;
    let [algorithm, digest] = parts.as_slice() else {
        return Err(damaged());
    };
    let algorithm = algorithm.tagged(SEQUENCE)?.items()?;
    let oid = algorithm.first().ok_or_else(damaged)?.oid()?;
    let digest = digest.octets(OCTET_STRING)?;
    match oid {
        SHA1 => mac_with::<Sha1>(64, contents, password, &salt, iterations, &digest, cancel),
        SHA256 => mac_with::<Sha256>(64, contents, password, &salt, iterations, &digest, cancel),
        SHA384 => mac_with::<Sha384>(128, contents, password, &salt, iterations, &digest, cancel),
        SHA512 => mac_with::<Sha512>(128, contents, password, &salt, iterations, &digest, cancel),
        _ => Err(CertificateError::Unsupported(UNSUPPORTED_MAC)),
    }
}

fn mac_with<D: EagerHash>(
    block: usize,
    contents: &[u8],
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    expected: &[u8],
    cancel: &CancelToken,
) -> Result<bool, CertificateError> {
    let mut key = Zeroizing::new(vec![0_u8; <D as Digest>::output_size()]);
    pkcs12_kdf::<D>(block, password, salt, 3, iterations, &mut key, cancel)?;
    let mut mac = <Hmac<D> as hmac::KeyInit>::new_from_slice(&key)
        .map_err(|_| CertificateError::Unsupported(UNSUPPORTED_MAC))?;
    mac.update(contents);
    // Constant time.
    Ok(mac.verify_slice(expected).is_ok())
}

/// The block cipher of an encrypted safe or key.
enum Cbc {
    Aes128(Box<Aes128>),
    Aes192(Box<Aes192>),
    Aes256(Box<Aes256>),
    Tdes(Box<TdesEde3>),
}

impl Cbc {
    fn new(oid: &[u8], key: &[u8]) -> Result<Self, CertificateError> {
        let bad = |_| damaged();
        Ok(match oid {
            AES128_CBC => Self::Aes128(Box::new(Aes128::new_from_slice(key).map_err(bad)?)),
            AES192_CBC => Self::Aes192(Box::new(Aes192::new_from_slice(key).map_err(bad)?)),
            AES256_CBC => Self::Aes256(Box::new(Aes256::new_from_slice(key).map_err(bad)?)),
            DES_EDE3_CBC => Self::Tdes(Box::new(TdesEde3::new_from_slice(key).map_err(bad)?)),
            _ => return Err(CertificateError::Unsupported(UNSUPPORTED_CIPHER)),
        })
    }

    /// The key length of the cipher `oid`.
    fn key_len(oid: &[u8]) -> Result<usize, CertificateError> {
        match oid {
            AES128_CBC => Ok(16),
            AES192_CBC | DES_EDE3_CBC => Ok(24),
            AES256_CBC => Ok(32),
            _ => Err(CertificateError::Unsupported(UNSUPPORTED_CIPHER)),
        }
    }

    fn block(&self) -> usize {
        match self {
            Self::Tdes(_) => 8,
            _ => 16,
        }
    }

    /// `data` decrypted in CBC mode with `iv`, its PKCS #7 padding removed;
    /// `None` when the padding is not valid (a wrong password).
    fn decrypt(&self, iv: &[u8], data: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let size = self.block();
        if iv.len() != size || data.is_empty() || !data.len().is_multiple_of(size) {
            return None;
        }
        let mut vector = [0_u8; 16];
        vector[..size].copy_from_slice(iv);
        let mut plain = Zeroizing::new(data.to_vec());
        match self {
            Self::Aes128(aes) => cbc_decrypt::<16>(&mut plain, &vector, |chunk| {
                let mut array = Array::from(*chunk);
                aes.decrypt_block(&mut array);
                *chunk = array.into();
            }),
            Self::Aes192(aes) => cbc_decrypt::<16>(&mut plain, &vector, |chunk| {
                let mut array = Array::from(*chunk);
                aes.decrypt_block(&mut array);
                *chunk = array.into();
            }),
            Self::Aes256(aes) => cbc_decrypt::<16>(&mut plain, &vector, |chunk| {
                let mut array = Array::from(*chunk);
                aes.decrypt_block(&mut array);
                *chunk = array.into();
            }),
            Self::Tdes(tdes) => cbc_decrypt::<8>(&mut plain, &vector, |chunk| {
                let mut array = Array::from(*chunk);
                tdes.decrypt_block(&mut array);
                *chunk = array.into();
            }),
        }
        let pad = usize::from(*plain.last()?);
        if pad == 0
            || pad > size
            || plain[plain.len() - pad..]
                .iter()
                .any(|&byte| usize::from(byte) != pad)
        {
            return None;
        }
        let len = plain.len() - pad;
        plain.truncate(len);
        Some(plain)
    }
}

/// The password in the forms writers use: UTF-8 (OpenSSL's PBES2) and the
/// `BMPString` of the PKCS #12 key derivation.
struct Passwords<'a> {
    utf8: &'a str,
    bmp: Zeroizing<Vec<u8>>,
    /// Key derivation rounds spent on the file's safes and keys so far.
    spent: std::cell::Cell<u64>,
}

impl Passwords<'_> {
    /// Counts `rounds` more rounds of key derivation: refused past
    /// [`MAX_TOTAL_ITERATIONS`].
    fn spend(&self, rounds: u64) -> Result<(), CertificateError> {
        let spent = self.spent.get().saturating_add(rounds);
        if spent > MAX_TOTAL_ITERATIONS {
            return Err(CertificateError::Unsupported(TOO_COSTLY));
        }
        self.spent.set(spent);
        Ok(())
    }
}

/// `data` decrypted as `algorithm` (an `AlgorithmIdentifier`) says, with
/// `passwords`; `Ok(None)` when the password does not decrypt it.
fn decrypt(
    algorithm: Tlv<'_>,
    data: &[u8],
    passwords: &Passwords<'_>,
    cancel: &CancelToken,
) -> Result<Option<Zeroizing<Vec<u8>>>, CertificateError> {
    let parts = algorithm.tagged(SEQUENCE)?.items()?;
    let [oid, parameters] = parts.as_slice() else {
        return Err(damaged());
    };
    let oid = oid.oid()?;
    if oid == PBES2 {
        return decrypt_pbes2(*parameters, data, passwords, cancel);
    }
    let Some((&number, prefix)) = oid.split_last() else {
        return Err(damaged());
    };
    if prefix != PKCS12_PBE || !matches!(number, PBE_3DES_3KEY | PBE_3DES_2KEY) {
        return Err(CertificateError::Unsupported(UNSUPPORTED_CIPHER));
    }
    // pbeWithSHAAnd3-KeyTripleDES-CBC: salt and rounds; the key and IV come
    // from the PKCS #12 key derivation with SHA-1.
    let parameters = parameters.tagged(SEQUENCE)?.items()?;
    let [salt, iterations] = parameters.as_slice() else {
        return Err(damaged());
    };
    let salt = salt.octets(OCTET_STRING)?;
    let iterations = iterations.small()?;
    // The key (24 bytes: two SHA-1 blocks) and the IV.
    passwords.spend(u64::from(iterations) * 3)?;
    let mut key = Zeroizing::new([0_u8; 24]);
    let key_len = if number == PBE_3DES_3KEY { 24 } else { 16 };
    pkcs12_kdf::<Sha1>(
        64,
        &passwords.bmp,
        &salt,
        1,
        iterations,
        &mut key[..key_len],
        cancel,
    )?;
    if key_len == 16 {
        // Two-key 3DES: K1 K2 K1.
        let (first, rest) = key.split_at_mut(16);
        rest.copy_from_slice(&first[..8]);
    }
    let mut iv = [0_u8; 8];
    pkcs12_kdf::<Sha1>(64, &passwords.bmp, &salt, 2, iterations, &mut iv, cancel)?;
    Ok(Cbc::new(DES_EDE3_CBC, &key[..])?.decrypt(&iv, data))
}

/// `data` decrypted with PBES2 (`parameters` its `PBES2-params`).
fn decrypt_pbes2(
    parameters: Tlv<'_>,
    data: &[u8],
    passwords: &Passwords<'_>,
    cancel: &CancelToken,
) -> Result<Option<Zeroizing<Vec<u8>>>, CertificateError> {
    let parts = parameters.tagged(SEQUENCE)?.items()?;
    let [derivation, scheme] = parts.as_slice() else {
        return Err(damaged());
    };
    let derivation = derivation.tagged(SEQUENCE)?.items()?;
    let [kdf_oid, kdf_parameters] = derivation.as_slice() else {
        return Err(damaged());
    };
    if kdf_oid.oid()? != PBKDF2 {
        return Err(CertificateError::Unsupported(UNSUPPORTED_CIPHER));
    }
    let scheme = scheme.tagged(SEQUENCE)?.items()?;
    let [cipher_oid, iv] = scheme.as_slice() else {
        return Err(damaged());
    };
    let cipher_oid = cipher_oid.oid()?;
    let iv = iv.octets(OCTET_STRING)?;
    // PBKDF2-params: salt, rounds, an optional key length, an optional PRF
    // (HMAC-SHA-1 when left out).
    let fields = kdf_parameters.tagged(SEQUENCE)?.items()?;
    let (salt, rest) = fields.split_first().ok_or_else(damaged)?;
    let salt = salt.octets(OCTET_STRING)?;
    let (iterations, rest) = rest.split_first().ok_or_else(damaged)?;
    let iterations = iterations.small()?;
    let mut hash = Hash::Sha1;
    let mut key_len = Cbc::key_len(cipher_oid)?;
    for field in rest {
        match field.tag {
            INTEGER => {
                let wanted = usize::try_from(field.small()?).map_err(|_| damaged())?;
                if wanted != key_len {
                    return Err(damaged());
                }
                key_len = wanted;
            }
            SEQUENCE => {
                let prf = field.items()?;
                hash = match prf.first().ok_or_else(damaged)?.oid()? {
                    HMAC_SHA1 => Hash::Sha1,
                    HMAC_SHA256 => Hash::Sha256,
                    HMAC_SHA512 => Hash::Sha512,
                    _ => return Err(CertificateError::Unsupported(UNSUPPORTED_CIPHER)),
                };
            }
            _ => return Err(damaged()),
        }
    }
    if iterations == 0 || iterations > MAX_ITERATIONS {
        return Err(CertificateError::Unsupported(TOO_COSTLY));
    }
    if salt.len() > MAX_SALT {
        return Err(damaged());
    }
    // Both passwords, up to two blocks of the hash each.
    passwords.spend(u64::from(iterations) * 4)?;
    // OpenSSL takes the password as UTF-8; some writers as a BMPString
    // without its NUL.
    let bmp = &passwords.bmp[..passwords.bmp.len().saturating_sub(2)];
    for password in [passwords.utf8.as_bytes(), bmp] {
        let mut key = Zeroizing::new(vec![0_u8; key_len]);
        kdf::pbkdf2(hash, password, &salt, iterations, &mut key, cancel).map_err(|_| {
            if cancel.is_cancelled() {
                CertificateError::Cancelled
            } else {
                damaged()
            }
        })?;
        if let Some(plain) = Cbc::new(cipher_oid, &key)?.decrypt(&iv, data) {
            return Ok(Some(plain));
        }
    }
    Ok(None)
}

/// What the bags of a file hold.
#[derive(Default)]
struct Found {
    /// Private keys (PKCS #8, DER).
    keys: Vec<Zeroizing<Vec<u8>>>,
    /// Certificates (DER).
    certificates: Vec<Vec<u8>>,
    bags: usize,
    /// A safe or key could not be decrypted with the password.
    refused: bool,
    /// A safe or key uses an algorithm that is not read (the reason).
    unsupported: Option<&'static str>,
}

/// Reads the bags of the `SafeContents` `data` into `found`.
fn read_bags(
    data: &[u8],
    depth: usize,
    passwords: &Passwords<'_>,
    found: &mut Found,
    cancel: &CancelToken,
) -> Result<(), CertificateError> {
    for bag in whole(data, depth)?.tagged(SEQUENCE)?.items()? {
        found.bags += 1;
        if found.bags > MAX_BAGS {
            return Err(damaged());
        }
        let parts = bag.tagged(SEQUENCE)?.items()?;
        let (Some(kind), Some(value)) = (parts.first(), parts.get(1)) else {
            return Err(damaged());
        };
        let value = value.explicit()?;
        match kind.oid()? {
            KEY_BAG => found.keys.push(Zeroizing::new(raw(value)?)),
            SHROUDED_KEY_BAG => {
                let fields = value.tagged(SEQUENCE)?.items()?;
                let [algorithm, encrypted] = fields.as_slice() else {
                    return Err(damaged());
                };
                let encrypted = encrypted.octets(OCTET_STRING)?;
                match decrypt(*algorithm, &encrypted, passwords, cancel) {
                    Ok(Some(key)) => found.keys.push(key),
                    Ok(None) => found.refused = true,
                    Err(CertificateError::Unsupported(reason)) => found.unsupported = Some(reason),
                    Err(error) => return Err(error),
                }
            }
            CERT_BAG => {
                let fields = value.tagged(SEQUENCE)?.items()?;
                let [kind, certificate] = fields.as_slice() else {
                    return Err(damaged());
                };
                // Other kinds (SDSI certificates) are left out.
                if kind.oid()? == X509_CERTIFICATE {
                    let certificate = certificate.explicit()?.octets(OCTET_STRING)?;
                    found.certificates.push(certificate.into_owned());
                }
            }
            SAFE_CONTENTS_BAG => {
                read_bags(&raw(value)?, value.depth + 1, passwords, found, cancel)?;
            }
            // CRL and secret bags hold nothing to use.
            _ => {}
        }
    }
    Ok(())
}

/// The encoding of `value` (tag, length and contents) as DER with a
/// definite length (the contents re-encoded only when they had an
/// indefinite length).
fn raw(value: Tlv<'_>) -> Result<Vec<u8>, CertificateError> {
    let len = value.content.len();
    let mut out = vec![value.tag];
    if len < 0x80 {
        out.push(u8::try_from(len).map_err(|_| damaged())?);
    } else {
        let bytes = u32::try_from(len).map_err(|_| damaged())?.to_be_bytes();
        let skip = bytes.iter().take_while(|&&byte| byte == 0).count();
        out.push(0x80 | u8::try_from(4 - skip).map_err(|_| damaged())?);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(value.content);
    Ok(out)
}

/// The modulus of a certificate's RSA key and its subject's common name.
type KeyOf = (Vec<u8>, Option<String>);

/// The modulus (big-endian, without leading zeros) and the subject's common
/// name of the X.509 certificate `der`; `None` when it holds no RSA key.
fn certificate_key(der: &[u8]) -> Result<Option<KeyOf>, CertificateError> {
    let certificate = whole(der, 0)?.tagged(SEQUENCE)?.items()?;
    let tbs = certificate
        .first()
        .ok_or_else(damaged)?
        .tagged(SEQUENCE)?
        .items()?;
    // An explicit version comes first; then serial number, signature
    // algorithm, issuer, validity, subject and the public key.
    let fields = match tbs.first() {
        Some(first) if first.tag == CONTEXT_0 => &tbs[1..],
        _ => &tbs[..],
    };
    let (Some(subject), Some(key)) = (fields.get(4), fields.get(5)) else {
        return Err(damaged());
    };
    let name = common_name(*subject)?;
    let key = key.tagged(SEQUENCE)?.items()?;
    let [algorithm, bits] = key.as_slice() else {
        return Err(damaged());
    };
    let algorithm = algorithm.tagged(SEQUENCE)?.items()?;
    if algorithm.first().ok_or_else(damaged)?.oid()?
        != [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01]
    {
        return Ok(None);
    }
    let bits = bits.tagged(BIT_STRING)?.content;
    let (&unused, public) = bits.split_first().ok_or_else(damaged)?;
    if unused != 0 {
        return Err(damaged());
    }
    let public = whole(public, 0)?.tagged(SEQUENCE)?.items()?;
    let modulus = public.first().ok_or_else(damaged)?.tagged(INTEGER)?.content;
    let modulus = modulus
        .iter()
        .copied()
        .skip_while(|&byte| byte == 0)
        .collect();
    Ok(Some((modulus, name)))
}

/// The last common name of the X.509 name `name`.
fn common_name(name: Tlv<'_>) -> Result<Option<String>, CertificateError> {
    let mut found = None;
    for set in name.tagged(SEQUENCE)?.items()? {
        for attribute in set.tagged(SET)?.items()? {
            let parts = attribute.tagged(SEQUENCE)?.items()?;
            let [kind, value] = parts.as_slice() else {
                return Err(damaged());
            };
            if kind.oid()? != COMMON_NAME {
                continue;
            }
            let text = match value.tag {
                // BMPString.
                0x1E => {
                    let units: Vec<u16> = value
                        .content
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| u16::from_be_bytes(*pair))
                        .collect();
                    String::from_utf16_lossy(&units)
                }
                // UTF8String, PrintableString, T61String, IA5String.
                0x0C | 0x13 | 0x14 | 0x16 => String::from_utf8_lossy(value.content).into_owned(),
                _ => continue,
            };
            found = Some(
                text.chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_NAME)
                    .collect(),
            );
        }
    }
    Ok(found)
}

/// The certificates with their RSA private keys that the PKCS #12 file
/// `bytes` holds, opened with `password` (an empty one as no password).
///
/// # Errors
///
/// [`CertificateError::WrongPassword`] when the password does not open the
/// file, [`CertificateError::NoKey`] when it holds no certificate with its
/// key, [`CertificateError::Unsupported`] and [`CertificateError::Invalid`]
/// (naming the reason) when it cannot be read, and
/// [`CertificateError::Cancelled`].
pub fn load_pkcs12(
    bytes: &[u8],
    password: &str,
    cancel: &CancelToken,
) -> Result<Vec<Certificate>, CertificateError> {
    if bytes.len() > MAX_PKCS12_BYTES {
        return Err(CertificateError::Invalid(TOO_LARGE));
    }
    let pfx = whole(bytes, 0)?.tagged(SEQUENCE)?.items()?;
    let (Some(version), Some(auth_safe)) = (pfx.first(), pfx.get(1)) else {
        return Err(damaged());
    };
    if version.small()? != 3 || pfx.len() > 3 {
        return Err(damaged());
    }
    let auth_safe = auth_safe.tagged(SEQUENCE)?.items()?;
    let kind = auth_safe.first().ok_or_else(damaged)?.oid()?;
    if kind == SIGNED_DATA {
        return Err(CertificateError::Unsupported(UNSUPPORTED_MODE));
    }
    if kind != DATA {
        return Err(damaged());
    }
    let contents = auth_safe
        .get(1)
        .ok_or_else(damaged)?
        .explicit()?
        .octets(OCTET_STRING)?;
    let passwords = Passwords {
        utf8: password,
        bmp: bmp_password(password),
        spent: std::cell::Cell::new(0),
    };
    if let Some(mac_data) = pfx.get(2) {
        let items = mac_data.tagged(SEQUENCE)?.items()?;
        let algorithm = items
            .first()
            .and_then(|info| info.items().ok())
            .and_then(|info| info.first().and_then(|algorithm| algorithm.items().ok()))
            .and_then(|algorithm| algorithm.first().and_then(|oid| oid.oid().ok()));
        if algorithm == Some(PBMAC1) {
            return Err(CertificateError::Unsupported(UNSUPPORTED_MAC));
        }
        let mut matches = mac_matches(*mac_data, &contents, &passwords.bmp, cancel)?;
        // No password at all: some writers derive from no bytes rather
        // than from a lone NUL.
        if !matches && password.is_empty() {
            matches = mac_matches(*mac_data, &contents, &[], cancel)?;
        }
        if !matches {
            return Err(CertificateError::WrongPassword);
        }
    }
    let mut found = Found::default();
    for safe in whole(&contents, 1)?.tagged(SEQUENCE)?.items()? {
        if cancel.is_cancelled() {
            return Err(CertificateError::Cancelled);
        }
        let parts = safe.tagged(SEQUENCE)?.items()?;
        let kind = parts.first().ok_or_else(damaged)?.oid()?;
        let content = parts.get(1).ok_or_else(damaged)?.explicit()?;
        match kind {
            DATA => read_bags(
                &content.octets(OCTET_STRING)?,
                content.depth + 1,
                &passwords,
                &mut found,
                cancel,
            )?,
            ENCRYPTED_DATA => {
                // EncryptedData: version, then EncryptedContentInfo (type,
                // algorithm, [0] IMPLICIT the encrypted bytes).
                let fields = content.tagged(SEQUENCE)?.items()?;
                let info = fields
                    .get(1)
                    .ok_or_else(damaged)?
                    .tagged(SEQUENCE)?
                    .items()?;
                let [_, algorithm, encrypted] = info.as_slice() else {
                    return Err(damaged());
                };
                let encrypted = encrypted.octets(CONTEXT_0_PRIMITIVE)?;
                match decrypt(*algorithm, &encrypted, &passwords, cancel) {
                    Ok(Some(plain)) => {
                        read_bags(&plain, content.depth + 1, &passwords, &mut found, cancel)?;
                    }
                    Ok(None) => found.refused = true,
                    Err(CertificateError::Unsupported(reason)) => found.unsupported = Some(reason),
                    Err(error) => return Err(error),
                }
            }
            ENVELOPED_DATA => found.unsupported = Some(UNSUPPORTED_MODE),
            _ => {}
        }
    }
    pair(&found)
}

/// The certificates of `found` paired with their keys (by modulus).
fn pair(found: &Found) -> Result<Vec<Certificate>, CertificateError> {
    let mut certificates = Vec::new();
    let mut other_keys = false;
    for der in &found.keys {
        let Ok(key) = rsa::PrivateKey::from_pkcs8_der(der) else {
            other_keys = true;
            continue;
        };
        let wanted = modulus(&key);
        let mut matching = None;
        for certificate in &found.certificates {
            if let Ok(Some((modulus, name))) = certificate_key(certificate)
                && modulus[..] == wanted[..]
            {
                let thumbprint: [u8; 20] = Sha1::digest(certificate).into();
                matching = Some((thumbprint, name));
                break;
            }
        }
        if let Some((thumbprint, name)) = matching {
            certificates.push(Certificate::new(key, thumbprint, name));
        }
    }
    if !certificates.is_empty() {
        return Ok(certificates);
    }
    // Without a MAC a wrong password shows only here.
    if found.refused {
        return Err(CertificateError::WrongPassword);
    }
    if let Some(reason) = found.unsupported {
        return Err(CertificateError::Unsupported(reason));
    }
    if other_keys {
        return Err(CertificateError::Unsupported(NOT_RSA));
    }
    Err(CertificateError::NoKey)
}

#[cfg(test)]
#[path = "pkcs12_tests.rs"]
mod tests;

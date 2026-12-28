//! fscrypt: the encrypted folders of ext4, read-only (after the kernel's
//! `Documentation/filesystems/fscrypt.rst`; no kernel code is used).
//!
//! An encrypted inode carries an encryption context (the extended attribute
//! of index 9, name `c`): the policy of its folder tree ([`Policy`]: the
//! contents and file name modes, the flags, the master key's descriptor (v1)
//! or identifier (v2)) and a 16-byte nonce of its own ([`Context`]). The
//! master key of a policy ([`FolderKey`]) comes from the `fscrypt` tool's
//! metadata on the volume ([`protector`]: a passphrase unlocks a protector,
//! whose key unwraps the policy key) and is checked against the policy (the
//! v2 key identifier, the v1 descriptor).
//!
//! Per-file keys ([`FolderKey::cipher`]): v1 policies encrypt the master key
//! with AES-128-ECB keyed by the nonce; v2 policies use HKDF-SHA512 with the
//! kernel's info strings (`fscrypt\0`, a context byte, then the nonce, or
//! the mode and the file system UUID for `IV_INO_LBLK_64` and
//! `IV_INO_LBLK_32`, whose IVs also hold the inode number or its `SipHash`).
//! Names are AES-256-CTS-CBC (CS3, zero-padded to the policy's padding),
//! contents AES-256-XTS by data unit (the block size unless the v2 context
//! sets one). Without a key a name is shown as the kernel's no-key name
//! ([`nokey_name`]). Other modes (Adiantum, AES-128-CBC-ESSIV, SM4,
//! HCTR2) are refused naming the mode; `DIRECT_KEY` is valid only with
//! Adiantum (the kernel refuses it with AES), so it is refused with it.
//! Hardware-wrapped keys cannot be unwrapped outside their device and are
//! refused.
//!
//! Keys live in AES key schedules and [`Zeroizing`] buffers; `Debug` never
//! shows key material; unlocked keys are kept in memory only, in the
//! [`FolderKeys`] cache of the archive file system.
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

use aes::cipher::consts::U16;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes256};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha512};
use xts_mode::Xts128;
use zeroize::Zeroizing;

use super::UnlockError;
use crate::archive::vdisk::diagnosis::{Category, Item, Refusal};
use crate::archive::vdisk::{DiskError, invalid};
use crate::i18n::{Fill, gettext};
use crate::n_;
use crate::vfs::CancelToken;

pub mod protector;

/// The context versions.
const CONTEXT_V1: u8 = 1;
const CONTEXT_V2: u8 = 2;
/// The bytes of a v1 and of a v2 context.
pub const CONTEXT_V1_LEN: usize = 28;
pub const CONTEXT_V2_LEN: usize = 40;

/// Encryption modes.
pub const MODE_AES_256_XTS: u8 = 1;
pub const MODE_AES_256_CTS: u8 = 4;
const MODE_AES_128_CBC: u8 = 5;
const MODE_AES_128_CTS: u8 = 6;
const MODE_SM4_XTS: u8 = 7;
const MODE_SM4_CTS: u8 = 8;
const MODE_ADIANTUM: u8 = 9;
const MODE_AES_256_HCTR2: u8 = 10;

/// Policy flags.
pub const FLAG_PAD_MASK: u8 = 0x03;
pub const FLAG_DIRECT_KEY: u8 = 0x04;
pub const FLAG_IV_INO_LBLK_64: u8 = 0x08;
pub const FLAG_IV_INO_LBLK_32: u8 = 0x10;

/// HKDF contexts (the byte after `fscrypt\0` in the info).
const HKDF_KEY_IDENTIFIER: u8 = 1;
const HKDF_PER_FILE_KEY: u8 = 2;
const HKDF_IV_INO_LBLK_64_KEY: u8 = 4;
const HKDF_IV_INO_LBLK_32_KEY: u8 = 6;
const HKDF_INODE_HASH_KEY: u8 = 7;

/// The shortest encrypted name.
pub const MIN_NAME: usize = 16;
/// The ciphertext bytes a no-key name holds before the hash of the rest.
const NOKEY_BYTES: usize = 149;

/// Refused: a context or policy that breaks the kernel's rules.
pub const POLICY_DAMAGED: &str = n_!("the encryption policy of an encrypted folder is damaged");
/// Refused: a key that does not belong to the folder's policy.
pub const KEY_MISMATCH: &str =
    n_!("the key of this encrypted folder does not match its encryption policy");
/// Refused: a hardware-wrapped key.
pub const HARDWARE_WRAPPED: &str = n_!(
    "this folder is encrypted with a hardware-wrapped key, which only its own device can unwrap"
);

/// The kernel's name of the encryption mode `mode`.
pub fn mode_name(mode: u8) -> Option<&'static str> {
    Some(match mode {
        MODE_AES_256_XTS => "AES-256-XTS",
        2 => "AES-256-GCM",
        3 => "AES-256-CBC",
        MODE_AES_256_CTS => "AES-256-CTS-CBC",
        MODE_AES_128_CBC => "AES-128-CBC-ESSIV",
        MODE_AES_128_CTS => "AES-128-CTS-CBC",
        MODE_SM4_XTS => "SM4-XTS",
        MODE_SM4_CTS => "SM4-CTS-CBC",
        MODE_ADIANTUM => "Adiantum",
        MODE_AES_256_HCTR2 => "AES-256-HCTR2",
        _ => return None,
    })
}

/// A damaged context or policy.
fn damaged() -> DiskError {
    invalid(POLICY_DAMAGED)
}

/// A refusal of an encrypted folder (category Encrypted) with `message`.
pub(crate) fn refusal(message: String, items: Vec<Item>) -> DiskError {
    Refusal {
        category: Category::Encrypted,
        message,
        items,
        facts: Vec::new(),
    }
    .into()
}

/// What the key of a policy is known by.
/// `bytes` as lowercase hex, as the `fscrypt` tool names descriptors.
pub(crate) fn hex_text(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum KeyRef {
    /// A v1 policy's 8-byte master key descriptor.
    Descriptor([u8; 8]),
    /// A v2 policy's 16-byte master key identifier.
    Identifier([u8; 16]),
}

impl KeyRef {
    /// In lowercase hex, as the `fscrypt` tool names policies.
    pub fn hex(&self) -> String {
        let bytes: &[u8] = match self {
            Self::Descriptor(bytes) => bytes,
            Self::Identifier(bytes) => bytes,
        };
        hex_text(bytes)
    }
}

/// An encryption policy: what every inode of an encrypted folder tree shares.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Policy {
    pub contents: u8,
    pub filenames: u8,
    pub flags: u8,
    /// The log2 of the contents' data unit size; 0: the block size.
    pub log2_data_unit: u8,
    pub key: KeyRef,
}

impl Policy {
    /// 1 or 2.
    pub fn version(&self) -> u8 {
        match self.key {
            KeyRef::Descriptor(_) => 1,
            KeyRef::Identifier(_) => 2,
        }
    }

    /// The multiple encrypted names are padded to (4, 8, 16 or 32 bytes).
    pub fn padding(&self) -> usize {
        4 << (self.flags & FLAG_PAD_MASK)
    }

    /// Checks the policy as the kernel does, and that this reader decrypts
    /// it: a damaged policy is invalid, a valid one with another mode is
    /// refused naming the mode.
    pub fn check(&self) -> Result<(), DiskError> {
        let v2 = self.version() == 2;
        let known = if v2 {
            FLAG_PAD_MASK | FLAG_DIRECT_KEY | FLAG_IV_INO_LBLK_64 | FLAG_IV_INO_LBLK_32
        } else {
            FLAG_PAD_MASK | FLAG_DIRECT_KEY
        };
        let iv_flags = self.flags & (FLAG_DIRECT_KEY | FLAG_IV_INO_LBLK_64 | FLAG_IV_INO_LBLK_32);
        if self.flags & !known != 0 || iv_flags.count_ones() > 1 {
            return Err(damaged());
        }
        if self.log2_data_unit != 0 && !(9..=16).contains(&self.log2_data_unit) {
            return Err(damaged());
        }
        let valid = matches!(
            (self.contents, self.filenames),
            (MODE_AES_256_XTS, MODE_AES_256_CTS)
                | (MODE_AES_128_CBC, MODE_AES_128_CTS)
                | (MODE_ADIANTUM, MODE_ADIANTUM)
        ) || (v2
            && matches!(
                (self.contents, self.filenames),
                (MODE_AES_256_XTS, MODE_AES_256_HCTR2) | (MODE_SM4_XTS, MODE_SM4_CTS)
            ));
        if !valid {
            return Err(damaged());
        }
        if (self.contents, self.filenames) != (MODE_AES_256_XTS, MODE_AES_256_CTS) {
            let name = |mode| mode_name(mode).unwrap_or_default();
            let mode = if self.contents == MODE_AES_256_XTS {
                name(self.filenames).to_owned()
            } else if self.contents == self.filenames {
                name(self.contents).to_owned()
            } else {
                format!("{}/{}", name(self.contents), name(self.filenames))
            };
            return Err(refusal(
                // Translators: {mode} is an encryption mode such as "Adiantum".
                gettext("this folder is encrypted with {mode}, which is not supported")
                    .fill(&[("mode", &mode)]),
                vec![
                    Item::new("contents", name(self.contents)),
                    Item::new("filenames", name(self.filenames)),
                ],
            ));
        }
        // DIRECT_KEY needs a mode with 32-byte IVs (Adiantum): the kernel
        // refuses it with AES.
        if iv_flags == FLAG_DIRECT_KEY {
            return Err(damaged());
        }
        Ok(())
    }
}

/// The encryption context of an inode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Context {
    pub policy: Policy,
    pub nonce: [u8; 16],
}

impl Context {
    /// Parses the value of the context attribute (v1: 28 bytes, v2: 40,
    /// reserved bytes zero). Does not check the policy ([`Policy::check`]).
    pub fn parse(value: &[u8]) -> Result<Self, DiskError> {
        let (version, len) = match value.first() {
            Some(&CONTEXT_V1) => (1, CONTEXT_V1_LEN),
            Some(&CONTEXT_V2) => (2, CONTEXT_V2_LEN),
            _ => return Err(damaged()),
        };
        if value.len() != len {
            return Err(damaged());
        }
        let mut nonce = [0; 16];
        nonce.copy_from_slice(&value[len - 16..]);
        let (key, log2_data_unit) = if version == 1 {
            let mut descriptor = [0; 8];
            descriptor.copy_from_slice(&value[4..12]);
            (KeyRef::Descriptor(descriptor), 0)
        } else {
            if value[5..8] != [0; 3] {
                return Err(damaged());
            }
            let mut identifier = [0; 16];
            identifier.copy_from_slice(&value[8..24]);
            (KeyRef::Identifier(identifier), value[4])
        };
        Ok(Self {
            policy: Policy {
                contents: value[1],
                filenames: value[2],
                flags: value[3],
                log2_data_unit,
                key,
            },
            nonce,
        })
    }
}

type HmacSha512 = Hmac<Sha512>;
type HmacSha256 = Hmac<Sha256>;

/// HKDF-Expand with SHA-512 from the pseudorandom key `prk`, with the info
/// `fscrypt\0`, `context` and `info`, filling `out` (at most 255 blocks).
fn hkdf_expand(prk: &[u8], context: u8, info: &[u8], out: &mut [u8]) {
    let Ok(base) = <HmacSha512 as KeyInit>::new_from_slice(prk) else {
        return;
    };
    let mut previous = Zeroizing::new(Vec::new());
    for (counter, chunk) in (1_u8..).zip(out.chunks_mut(64)) {
        let mut mac = base.clone();
        mac.update(&previous);
        mac.update(b"fscrypt\0");
        mac.update(&[context]);
        mac.update(info);
        mac.update(&[counter]);
        let block = Zeroizing::new(mac.finalize().into_bytes().to_vec());
        chunk.copy_from_slice(&block[..chunk.len()]);
        *previous = block.to_vec();
    }
}

/// HKDF-Extract with SHA-512 and the all-zero salt.
fn hkdf_extract(master: &[u8]) -> Zeroizing<Vec<u8>> {
    let mac = <HmacSha512 as KeyInit>::new_from_slice(&[0; 64])
        .map(|mac| mac.chain_update(master).finalize().into_bytes().to_vec())
        .unwrap_or_default();
    Zeroizing::new(mac)
}

/// HKDF-SHA256 without salt and info (the `fscrypt` tool's key stretching),
/// filling `out`.
pub(crate) fn hkdf_sha256(ikm: &[u8], out: &mut [u8]) {
    let Ok(extract) = <HmacSha256 as KeyInit>::new_from_slice(&[0; 32]) else {
        return;
    };
    let prk = Zeroizing::new(extract.chain_update(ikm).finalize().into_bytes().to_vec());
    let Ok(base) = <HmacSha256 as KeyInit>::new_from_slice(&prk) else {
        return;
    };
    let mut previous = Zeroizing::new(Vec::new());
    for (counter, chunk) in (1_u8..).zip(out.chunks_mut(32)) {
        let mut mac = base.clone();
        mac.update(&previous);
        mac.update(&[counter]);
        let block = Zeroizing::new(mac.finalize().into_bytes().to_vec());
        chunk.copy_from_slice(&block[..chunk.len()]);
        *previous = block.to_vec();
    }
}

/// The first 8 bytes of the double SHA-512 of `key`: the v1 descriptor the
/// `fscrypt` tool gives keys (and protectors).
pub(crate) fn v1_descriptor(key: &[u8]) -> [u8; 8] {
    let first = Zeroizing::new(Sha512::digest(key).to_vec());
    let second = Sha512::digest(&first[..]);
    let mut out = [0; 8];
    out.copy_from_slice(&second[..8]);
    out
}

/// SipHash-2-4 of the 8 little-endian bytes of `value` under `key`.
pub(crate) fn siphash(key: &[u8; 16], value: u64) -> u64 {
    let mut k = [0; 8];
    k.copy_from_slice(&key[..8]);
    let k0 = u64::from_le_bytes(k);
    k.copy_from_slice(&key[8..]);
    let k1 = u64::from_le_bytes(k);
    let mut v = [
        k0 ^ 0x736f_6d65_7073_6575,
        k1 ^ 0x646f_7261_6e64_6f6d,
        k0 ^ 0x6c79_6765_6e65_7261,
        k1 ^ 0x7465_6462_7974_6573,
    ];
    let round = |v: &mut [u64; 4]| {
        v[0] = v[0].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(13) ^ v[0];
        v[0] = v[0].rotate_left(32);
        v[2] = v[2].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(16) ^ v[2];
        v[0] = v[0].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(21) ^ v[0];
        v[2] = v[2].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(17) ^ v[2];
        v[2] = v[2].rotate_left(32);
    };
    for word in [value, 8 << 56] {
        v[3] ^= word;
        round(&mut v);
        round(&mut v);
        v[0] ^= word;
    }
    v[2] ^= 0xFF;
    for _ in 0..4 {
        round(&mut v);
    }
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

/// The kernel's no-key name of the encrypted name `ciphertext`
/// (`fscrypt_fname_disk_to_usr`): base64url (no padding) of the folder hash
/// `hash` and minor hash `minor` (32-bit little-endian words; zeros where
/// the file system passes none, as for link targets), the ciphertext up to
/// 149 bytes, and the SHA-256 of the rest.
pub fn nokey_name(hash: u32, minor: u32, ciphertext: &[u8]) -> String {
    let mut raw = Vec::with_capacity(8 + NOKEY_BYTES + 32);
    raw.extend_from_slice(&hash.to_le_bytes());
    raw.extend_from_slice(&minor.to_le_bytes());
    if ciphertext.len() <= NOKEY_BYTES {
        raw.extend_from_slice(ciphertext);
    } else {
        raw.extend_from_slice(&ciphertext[..NOKEY_BYTES]);
        raw.extend_from_slice(&Sha256::digest(&ciphertext[NOKEY_BYTES..]));
    }
    URL_SAFE_NO_PAD.encode(raw)
}

/// The master key of an encrypted folder's policy, checked against it.
/// Cheap to clone; `Debug` shows the policy only.
#[derive(Clone)]
pub struct FolderKey(Arc<KeyInner>);

struct KeyInner {
    policy: Policy,
    /// v1: the raw master key; v2: the HKDF-SHA512 pseudorandom key.
    secret: Zeroizing<Vec<u8>>,
    /// v2 `IV_INO_LBLK_32`: the key of the inode number hash.
    ino_hash_key: Option<Zeroizing<[u8; 16]>>,
}

impl fmt::Debug for FolderKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FolderKey")
            .field("policy", &self.0.policy)
            .finish_non_exhaustive()
    }
}

/// What a per-file cipher is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// File names in a folder, and symbolic link targets.
    Names,
    /// The data of a regular file.
    Contents,
}

impl FolderKey {
    /// The master key `master` of `policy` (checked with [`Policy::check`]):
    /// refused unless its v2 identifier (or the `fscrypt` tool's v1
    /// descriptor) is the policy's. Keys of another size than a raw key's
    /// (16 to 64 bytes) are hardware-wrapped.
    pub fn new(policy: Policy, master: &[u8]) -> Result<Self, DiskError> {
        policy.check()?;
        if !(16..=64).contains(&master.len()) {
            return Err(refusal(gettext(HARDWARE_WRAPPED), Vec::new()));
        }
        let mismatch = || refusal(gettext(KEY_MISMATCH), Vec::new());
        match policy.key {
            KeyRef::Descriptor(descriptor) => {
                // AES-256-XTS needs 64 bytes of a v1 key.
                if master.len() < 64 || v1_descriptor(master) != descriptor {
                    return Err(mismatch());
                }
                Ok(Self(Arc::new(KeyInner {
                    policy,
                    secret: Zeroizing::new(master.to_vec()),
                    ino_hash_key: None,
                })))
            }
            KeyRef::Identifier(identifier) => {
                let prk = hkdf_extract(master);
                let mut found = [0; 16];
                hkdf_expand(&prk, HKDF_KEY_IDENTIFIER, &[], &mut found);
                if found != identifier {
                    return Err(mismatch());
                }
                let ino_hash_key = (policy.flags & FLAG_IV_INO_LBLK_32 != 0).then(|| {
                    let mut key = Zeroizing::new([0; 16]);
                    hkdf_expand(&prk, HKDF_INODE_HASH_KEY, &[], &mut key[..]);
                    key
                });
                Ok(Self(Arc::new(KeyInner {
                    policy,
                    secret: prk,
                    ino_hash_key,
                })))
            }
        }
    }

    pub fn policy(&self) -> &Policy {
        &self.0.policy
    }

    /// The cipher of the inode `ino` whose nonce is `nonce`, for `usage`, on
    /// the file system whose UUID is `uuid`.
    pub fn cipher(
        &self,
        usage: Use,
        nonce: &[u8; 16],
        ino: u32,
        uuid: &[u8; 16],
    ) -> Result<FileCipher, DiskError> {
        let inner = &self.0;
        let policy = inner.policy;
        let (mode, size) = match usage {
            Use::Names => (policy.filenames, 32),
            Use::Contents => (policy.contents, 64),
        };
        let mut key = Zeroizing::new(vec![0; size]);
        let mut iv = IvRule::Index;
        match policy.key {
            KeyRef::Descriptor(_) => {
                // AES-128-ECB of the master key, keyed by the nonce.
                let ecb = Aes128::new_from_slice(nonce).map_err(|_| damaged())?;
                let master = inner.secret.get(..size).ok_or_else(damaged)?;
                key.copy_from_slice(master);
                let (blocks, _) = Array::<u8, U16>::slice_as_chunks_mut(&mut key[..]);
                ecb.encrypt_blocks(blocks);
            }
            KeyRef::Identifier(_) => {
                let mut mode_uuid = [0; 17];
                mode_uuid[0] = mode;
                mode_uuid[1..].copy_from_slice(uuid);
                if policy.flags & FLAG_IV_INO_LBLK_64 != 0 {
                    hkdf_expand(&inner.secret, HKDF_IV_INO_LBLK_64_KEY, &mode_uuid, &mut key);
                    iv = IvRule::Inode(ino);
                } else if policy.flags & FLAG_IV_INO_LBLK_32 != 0 {
                    hkdf_expand(&inner.secret, HKDF_IV_INO_LBLK_32_KEY, &mode_uuid, &mut key);
                    let hash_key = inner.ino_hash_key.as_ref().ok_or_else(damaged)?;
                    #[allow(clippy::cast_possible_truncation)]
                    let hashed = siphash(hash_key, u64::from(ino)) as u32;
                    iv = IvRule::Hashed(hashed);
                } else {
                    hkdf_expand(&inner.secret, HKDF_PER_FILE_KEY, nonce, &mut key);
                }
            }
        }
        let engine = match usage {
            Use::Names => Engine::Cts(Box::new(
                Aes256::new_from_slice(&key).map_err(|_| damaged())?,
            )),
            Use::Contents => {
                let (first, second) = key.split_at(32);
                Engine::Xts(Box::new(Xts128::new(
                    Aes256::new_from_slice(first).map_err(|_| damaged())?,
                    Aes256::new_from_slice(second).map_err(|_| damaged())?,
                )))
            }
        };
        Ok(FileCipher { engine, iv })
    }
}

/// How the IV of a data unit (or of a name: unit 0) is made.
#[derive(Clone, Copy, Debug)]
enum IvRule {
    /// The unit's index.
    Index,
    /// `IV_INO_LBLK_64`: the inode number above a 32-bit index.
    Inode(u32),
    /// `IV_INO_LBLK_32`: the inode number's hash plus the index, 32 bits.
    Hashed(u32),
}

enum Engine {
    Cts(Box<Aes256>),
    Xts(Box<Xts128<Aes256>>),
}

/// The cipher of one inode: its names (a folder, a link) or its contents.
pub struct FileCipher {
    engine: Engine,
    iv: IvRule,
}

impl fmt::Debug for FileCipher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileCipher")
            .field("iv", &self.iv)
            .finish_non_exhaustive()
    }
}

/// A damaged encrypted name or block.
fn damaged_data() -> DiskError {
    invalid(n_!("the encrypted data of an encrypted folder is damaged"))
}

impl FileCipher {
    /// The IV of the data unit `index` (16 bytes: the index, little-endian).
    fn iv(&self, index: u64) -> Result<Array<u8, U16>, DiskError> {
        let value = match self.iv {
            IvRule::Index => index,
            IvRule::Inode(ino) => {
                let index = u32::try_from(index).map_err(|_| damaged_data())?;
                u64::from(index) | (u64::from(ino) << 32)
            }
            IvRule::Hashed(hashed) => {
                let index = u32::try_from(index).map_err(|_| damaged_data())?;
                u64::from(hashed.wrapping_add(index))
            }
        };
        let mut iv = Array::<u8, U16>::default();
        iv[..8].copy_from_slice(&value.to_le_bytes());
        Ok(iv)
    }

    /// Decrypts the encrypted name (or link target) `ciphertext`: the name
    /// up to its first NUL (the padding).
    pub fn decrypt_name(&self, ciphertext: &[u8]) -> Result<Vec<u8>, DiskError> {
        let Engine::Cts(aes) = &self.engine else {
            return Err(damaged_data());
        };
        if ciphertext.len() < MIN_NAME {
            return Err(damaged_data());
        }
        let mut plain = Zeroizing::new(ciphertext.to_vec());
        cts_decrypt(aes, self.iv(0)?, &mut plain);
        let len = plain
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(plain.len());
        Ok(plain[..len].to_vec())
    }

    /// Decrypts the data unit `index` in place (whole AES blocks).
    pub fn decrypt_unit(&self, index: u64, data: &mut [u8]) -> Result<(), DiskError> {
        let Engine::Xts(xts) = &self.engine else {
            return Err(damaged_data());
        };
        if data.len() < 16 || !data.len().is_multiple_of(16) {
            return Err(damaged_data());
        }
        xts.decrypt_sector(data, self.iv(index)?);
        Ok(())
    }
}

/// AES-256-CBC with ciphertext stealing, CS3 (the kernel's `cts(cbc(aes))`:
/// the last two blocks always swapped), decrypting `data` (at least 16
/// bytes) in place.
fn cts_decrypt(aes: &Aes256, iv: Array<u8, U16>, data: &mut [u8]) {
    let len = data.len();
    if len < 16 {
        return;
    }
    let block = |bytes: &[u8]| {
        let mut out = Array::<u8, U16>::default();
        out.copy_from_slice(&bytes[..16]);
        out
    };
    let xor = |out: &mut [u8], with: &[u8]| {
        for (byte, other) in out.iter_mut().zip(with) {
            *byte ^= other;
        }
    };
    if len == 16 {
        let mut only = block(data);
        aes.decrypt_block(&mut only);
        xor(&mut only, &iv);
        data.copy_from_slice(&only);
        return;
    }
    let count = len.div_ceil(16);
    let tail = len - 16 * (count - 1);
    let mut previous = iv;
    for index in 0..count - 2 {
        let at = index * 16;
        let cipher = block(&data[at..]);
        let mut plain = cipher;
        aes.decrypt_block(&mut plain);
        xor(&mut plain, &previous);
        data[at..at + 16].copy_from_slice(&plain);
        previous = cipher;
    }
    let at = (count - 2) * 16;
    let mut last = block(&data[at..]);
    aes.decrypt_block(&mut last);
    let stolen = data[at + 16..].to_vec();
    let mut before = Array::<u8, U16>::default();
    before[..tail].copy_from_slice(&stolen);
    before[tail..].copy_from_slice(&last[tail..]);
    let mut final_part = last[..tail].to_vec();
    xor(&mut final_part, &stolen);
    let mut plain = before;
    aes.decrypt_block(&mut plain);
    xor(&mut plain, &previous);
    data[at..at + 16].copy_from_slice(&plain);
    data[at + 16..].copy_from_slice(&final_part);
    last.fill(0);
}

/// An encrypted folder whose key comes from a password: the lock a file
/// system hands out for a folder its scan left locked
/// ([`crate::archive::vdisk::VolumeFs::folder_lock`]). `Debug` never
/// shows key material.
pub trait LockedFolder: Send + Sync + fmt::Debug {
    /// A digest of everything unlocking depends on (the policy and the
    /// metadata read), for [`FolderKeys`]: changed metadata unlocks again.
    fn header_digest(&self) -> [u8; 32];
    /// Unlocks with `password` ([`UnlockError::WrongPassword`] when no
    /// protector accepts it), honouring `cancel` between protectors.
    fn unlock(&self, password: &[u8], cancel: &CancelToken) -> Result<FolderKey, UnlockError>;
}

/// The most unlocked folder keys a [`FolderKeys`] keeps.
pub const MAX_FOLDER_KEYS: usize = 32;

/// Unlocked encrypted folders of the running program, by an id the caller
/// makes from the image, the volume and [`LockedFolder::header_digest`]
/// ([`super::key_id`]): in memory only, bounded, cleared when the user
/// forgets the archive passwords.
#[derive(Default)]
pub struct FolderKeys {
    keys: Mutex<VecDeque<([u8; 32], FolderKey)>>,
}

impl fmt::Debug for FolderKeys {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.keys.lock().map_or(0, |keys| keys.len());
        formatter
            .debug_struct("FolderKeys")
            .field("keys", &count)
            .finish()
    }
}

impl FolderKeys {
    pub fn get(&self, id: &[u8; 32]) -> Option<FolderKey> {
        let keys = self.keys.lock().ok()?;
        keys.iter()
            .find(|(key, _)| key == id)
            .map(|(_, folder)| folder.clone())
    }

    pub fn insert(&self, id: [u8; 32], key: FolderKey) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.retain(|(found, _)| *found != id);
            keys.push_front((id, key));
            keys.truncate(MAX_FOLDER_KEYS);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.clear();
        }
    }
}

#[cfg(test)]
mod tests;

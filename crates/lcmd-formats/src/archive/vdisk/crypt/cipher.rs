//! The sector ciphers of dm-crypt style volumes: AES in XTS or CBC mode with a
//! `plain`, `plain64` or `essiv:sha256` IV, named as cryptsetup names them
//! (`aes-xts-plain64`, `aes-cbc-essiv:sha256`).
//!
//! Both directions: [`SectorCipher::decrypt`] for reading and
//! [`SectorCipher::encrypt`] for writing into encrypted disk images (the same
//! IV for the same sector number, so `decrypt(encrypt(x)) == x`).
//!
//! Key material lives only inside the AES key schedules (zeroized when
//! dropped, by the `zeroize` feature of `aes`); `Debug` shows the cipher name
//! and the key size, never the key.
use std::fmt;
use std::sync::Arc;

use aes::cipher::consts::U16;
use aes::cipher::{
    Array, BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt,
    BlockSizeUser, InnerIvInit, KeyInit,
};
use aes::{Aes128, Aes192, Aes256};
use sha2::{Digest, Sha256};
use xts_mode::Xts128;
use zeroize::Zeroizing;

use super::{SectorCipher, refused};
use crate::archive::vdisk::DiskError;
use crate::n_;

/// Refused cipher names (the name is not shown: it may be anything).
pub const UNSUPPORTED_CIPHER: &str = n_!("the encryption cipher of this volume is not supported");

/// The block mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// XTS: two keys of equal size (AES-128, -192 or -256 each).
    Xts,
    /// CBC: one key (AES-128, -192 or -256).
    Cbc,
}

/// How the IV of a sector is made from its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Iv {
    /// The low 32 bits of the sector number, little-endian.
    Plain,
    /// The 64-bit sector number, little-endian.
    Plain64,
    /// The `plain64` IV encrypted with AES-256 under the SHA-256 of the key.
    EssivSha256,
}

/// A parsed cipher specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CipherSpec {
    pub mode: Mode,
    pub iv: Iv,
}

impl CipherSpec {
    /// Parses a cryptsetup cipher name (`aes-xts-plain64`), case ignored.
    pub fn parse(spec: &str) -> Result<Self, DiskError> {
        let spec = spec.to_ascii_lowercase();
        let Some(rest) = spec.strip_prefix("aes-") else {
            return Err(refused(UNSUPPORTED_CIPHER));
        };
        Self::parse_mode(rest)
    }

    /// Parses a LUKS1 cipher name (`aes`) and mode (`xts-plain64`).
    pub fn parse_luks1(name: &str, mode: &str) -> Result<Self, DiskError> {
        if !name.eq_ignore_ascii_case("aes") {
            return Err(refused(UNSUPPORTED_CIPHER));
        }
        Self::parse_mode(&mode.to_ascii_lowercase())
    }

    fn parse_mode(mode: &str) -> Result<Self, DiskError> {
        let (mode, iv) = mode.split_once('-').ok_or(refused(UNSUPPORTED_CIPHER))?;
        let mode = match mode {
            "xts" => Mode::Xts,
            "cbc" => Mode::Cbc,
            _ => return Err(refused(UNSUPPORTED_CIPHER)),
        };
        let iv = match iv {
            "plain" => Iv::Plain,
            "plain64" => Iv::Plain64,
            "essiv:sha256" => Iv::EssivSha256,
            _ => return Err(refused(UNSUPPORTED_CIPHER)),
        };
        Ok(Self { mode, iv })
    }

    /// Whether keys of `len` bytes fit this cipher.
    pub fn accepts_key(self, len: usize) -> bool {
        match self.mode {
            // cryptsetup and dm-crypt take `aes-xts-plain64` with
            // `--key-size 384` (two AES-192 keys) too.
            Mode::Xts => matches!(len, 32 | 48 | 64),
            Mode::Cbc => matches!(len, 16 | 24 | 32),
        }
    }

    /// The cipher keyed with `key` (copied into the key schedules only).
    pub fn cipher(self, key: &[u8]) -> Result<Arc<dyn SectorCipher>, DiskError> {
        if !self.accepts_key(key.len()) {
            return Err(refused(UNSUPPORTED_CIPHER));
        }
        let engine = match self.mode {
            Mode::Xts => {
                let (first, second) = key.split_at(key.len() / 2);
                match first.len() {
                    16 => Engine::Xts128(Box::new(Xts128::new(aes_key(first)?, aes_key(second)?))),
                    24 => Engine::Xts192(Box::new(Xts128::new(aes_key(first)?, aes_key(second)?))),
                    _ => Engine::Xts256(Box::new(Xts128::new(aes_key(first)?, aes_key(second)?))),
                }
            }
            Mode::Cbc => Engine::Cbc(Box::new(Aes::new(key)?)),
        };
        let essiv = match self.iv {
            Iv::EssivSha256 => {
                let salt = Zeroizing::new(Sha256::digest(key));
                Some(aes_key::<Aes256>(&salt[..])?)
            }
            Iv::Plain | Iv::Plain64 => None,
        };
        Ok(Arc::new(AesSectors {
            spec: self,
            key_bits: key.len() * 8,
            engine,
            essiv,
        }))
    }
}

fn aes_key<C: KeyInit>(key: &[u8]) -> Result<C, DiskError> {
    C::new_from_slice(key).map_err(|_| refused(UNSUPPORTED_CIPHER))
}

/// AES with one of its key sizes.
enum Aes {
    A128(Aes128),
    A192(Aes192),
    A256(Aes256),
}

impl Aes {
    fn new(key: &[u8]) -> Result<Self, DiskError> {
        Ok(match key.len() {
            16 => Self::A128(aes_key(key)?),
            24 => Self::A192(aes_key(key)?),
            32 => Self::A256(aes_key(key)?),
            _ => return Err(refused(UNSUPPORTED_CIPHER)),
        })
    }
}

enum Engine {
    Xts128(Box<Xts128<Aes128>>),
    Xts192(Box<Xts128<Aes192>>),
    Xts256(Box<Xts128<Aes256>>),
    Cbc(Box<Aes>),
}

/// AES-XTS or AES-CBC sectors.
struct AesSectors {
    spec: CipherSpec,
    key_bits: usize,
    engine: Engine,
    /// The ESSIV cipher (AES-256 under the SHA-256 of the key).
    essiv: Option<Aes256>,
}

impl fmt::Debug for AesSectors {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AesSectors")
            .field("spec", &self.spec)
            .field("key_bits", &self.key_bits)
            .finish_non_exhaustive()
    }
}

fn cbc_decrypt<C>(cipher: &C, iv: &Array<u8, U16>, data: &mut [u8])
where
    C: BlockCipherDecrypt + BlockSizeUser<BlockSize = U16> + Clone,
{
    let (blocks, _) = Array::<u8, U16>::slice_as_chunks_mut(data);
    cbc::Decryptor::inner_iv_init(cipher.clone(), iv).decrypt_blocks(blocks);
}

impl AesSectors {
    /// The IV (or XTS tweak) of sector number `sector`.
    fn iv(&self, sector: u64) -> Array<u8, U16> {
        let mut iv = Array::<u8, U16>::default();
        match self.spec.iv {
            #[allow(clippy::cast_possible_truncation)]
            Iv::Plain => iv[..4].copy_from_slice(&(sector as u32).to_le_bytes()),
            Iv::Plain64 | Iv::EssivSha256 => iv[..8].copy_from_slice(&sector.to_le_bytes()),
        }
        if let Some(essiv) = &self.essiv {
            essiv.encrypt_block(&mut iv);
        }
        iv
    }
}

fn cbc_encrypt<C>(cipher: &C, iv: &Array<u8, U16>, data: &mut [u8])
where
    C: BlockCipherEncrypt + BlockSizeUser<BlockSize = U16> + Clone,
{
    let (blocks, _) = Array::<u8, U16>::slice_as_chunks_mut(data);
    cbc::Encryptor::inner_iv_init(cipher.clone(), iv).encrypt_blocks(blocks);
}

impl SectorCipher for AesSectors {
    fn decrypt(&self, sector: u64, data: &mut [u8]) {
        let iv = self.iv(sector);
        match &self.engine {
            Engine::Xts128(xts) => decrypt_xts(xts, data, iv),
            Engine::Xts192(xts) => decrypt_xts(xts, data, iv),
            Engine::Xts256(xts) => decrypt_xts(xts, data, iv),
            Engine::Cbc(aes) => match aes.as_ref() {
                Aes::A128(aes) => cbc_decrypt(aes, &iv, data),
                Aes::A192(aes) => cbc_decrypt(aes, &iv, data),
                Aes::A256(aes) => cbc_decrypt(aes, &iv, data),
            },
        }
    }

    fn can_encrypt(&self) -> bool {
        true
    }

    fn encrypt(&self, sector: u64, data: &mut [u8]) -> bool {
        // Whole AES blocks only (the callers write whole sectors): anything
        // else is refused rather than written half encrypted.
        if data.is_empty() || !data.len().is_multiple_of(16) {
            return false;
        }
        let iv = self.iv(sector);
        match &self.engine {
            Engine::Xts128(xts) => xts.encrypt_sector(data, iv),
            Engine::Xts192(xts) => xts.encrypt_sector(data, iv),
            Engine::Xts256(xts) => xts.encrypt_sector(data, iv),
            Engine::Cbc(aes) => match aes.as_ref() {
                Aes::A128(aes) => cbc_encrypt(aes, &iv, data),
                Aes::A192(aes) => cbc_encrypt(aes, &iv, data),
                Aes::A256(aes) => cbc_encrypt(aes, &iv, data),
            },
        }
        true
    }
}

fn decrypt_xts<C>(xts: &Xts128<C>, data: &mut [u8], tweak: Array<u8, U16>)
where
    C: BlockCipherEncrypt + BlockCipherDecrypt + BlockSizeUser<BlockSize = U16>,
{
    // Sectors are whole AES blocks (checked by the callers); a shorter
    // buffer is left as it is rather than panicking in the XTS crate.
    if data.len() >= 16 {
        xts.decrypt_sector(data, tweak);
    }
}

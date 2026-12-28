//! Key derivation for encrypted volumes: PBKDF2 (HMAC-SHA-1, -SHA-256,
//! -SHA-512), Argon2i and Argon2id, and the LUKS anti-forensic splitter
//! (AF merge), each bounded so that a hostile header cannot hang the program
//! or exhaust its memory ([`KdfLimits`]).
//!
//! PBKDF2 is computed here (on top of `hmac`) rather than with the `pbkdf2`
//! crate so that it checks the cancel token every [`CANCEL_CHECK`] rounds:
//! unlocking runs on a worker thread and the user may give up. Argon2 runs
//! in one call of the `argon2` crate and cannot be interrupted: its cost is
//! bounded instead (memory and passes, [`KdfLimits`]); cancellation is seen
//! after it, between keyslots.

use hmac::digest::block_api::EagerHash;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use zeroize::{Zeroize, Zeroizing};

use super::refused;
use crate::archive::vdisk::DiskError;
use crate::i18n::{Fill, gettext};
use crate::n_;
use crate::vfs::CancelToken;

/// PBKDF2 rounds between two looks at the cancel token.
pub const CANCEL_CHECK: u32 = 4096;
/// Refused hash names.
pub const UNSUPPORTED_HASH: &str =
    n_!("the hash function of this encrypted volume is not supported");
/// Refused key derivation functions.
pub const UNSUPPORTED_KDF: &str =
    n_!("the key derivation function of this encrypted volume is not supported");
/// Above [`KdfLimits`].
pub const KDF_TOO_COSTLY: &str = n_!(
    "unlocking this encrypted volume would take too long (its key derivation cost is too high)"
);

/// The hash of a PBKDF2 or of the AF splitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha256,
    Sha512,
}

impl Hash {
    /// The hash named `name` (`sha256`), case ignored.
    pub fn parse(name: &str) -> Result<Self, DiskError> {
        match name.to_ascii_lowercase().as_str() {
            "sha1" => Ok(Self::Sha1),
            "sha256" => Ok(Self::Sha256),
            "sha512" => Ok(Self::Sha512),
            _ => Err(refused(UNSUPPORTED_HASH)),
        }
    }

    /// The digest size in bytes.
    pub fn size(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
            Self::Sha512 => 64,
        }
    }

    fn digest_into(self, parts: &[&[u8]], out: &mut [u8]) {
        fn run<D: Digest>(parts: &[&[u8]], out: &mut [u8]) {
            let mut hasher = D::new();
            for part in parts {
                hasher.update(part);
            }
            let mut digest = hasher.finalize();
            let len = out.len().min(digest.len());
            out[..len].copy_from_slice(&digest[..len]);
            digest.zeroize();
        }
        match self {
            Self::Sha1 => run::<Sha1>(parts, out),
            Self::Sha256 => run::<Sha256>(parts, out),
            Self::Sha512 => run::<Sha512>(parts, out),
        }
    }
}

/// Bounds on the cost of a key derivation read from a header. Above them a
/// volume is refused with [`KDF_TOO_COSTLY`] rather than tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfLimits {
    /// Most PBKDF2 rounds (cryptsetup's two-second default is a few million;
    /// this allows ten times a long `--iter-time`).
    pub pbkdf2_iterations: u32,
    /// Most Argon2 memory, in KiB (LUKS2 allows 4 GiB at most); also never
    /// more than half the memory the system reports available.
    pub argon2_memory_kib: u32,
    /// Most Argon2 passes.
    pub argon2_passes: u32,
    /// Most Argon2 lanes (computed one after the other here).
    pub argon2_lanes: u32,
    /// Most Argon2 work: memory (KiB) times passes.
    pub argon2_work: u64,
}

impl Default for KdfLimits {
    fn default() -> Self {
        Self {
            pbkdf2_iterations: 1 << 26,
            argon2_memory_kib: 4 << 20,
            argon2_passes: 1 << 10,
            argon2_lanes: 64,
            // 32 passes over 4 GiB.
            argon2_work: (4 << 20) * 32,
        }
    }
}

/// A key derivation function with its parameters, as a header gives them.
#[derive(Clone, PartialEq, Eq)]
pub enum Kdf {
    Pbkdf2 {
        hash: Hash,
        iterations: u32,
        salt: Vec<u8>,
    },
    Argon2 {
        /// Argon2id (else Argon2i).
        id: bool,
        passes: u32,
        memory_kib: u32,
        lanes: u32,
        salt: Vec<u8>,
    },
}

impl std::fmt::Debug for Kdf {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pbkdf2 {
                hash, iterations, ..
            } => formatter
                .debug_struct("Pbkdf2")
                .field("hash", hash)
                .field("iterations", iterations)
                .finish_non_exhaustive(),
            Self::Argon2 {
                id,
                passes,
                memory_kib,
                lanes,
                ..
            } => formatter
                .debug_struct("Argon2")
                .field("id", id)
                .field("passes", passes)
                .field("memory_kib", memory_kib)
                .field("lanes", lanes)
                .finish_non_exhaustive(),
        }
    }
}

/// Half the memory the system reports available (`MemAvailable` of
/// `/proc/meminfo`), in KiB; `None` where it cannot tell.
fn available_memory_kib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib / 2)
}

impl Kdf {
    /// Checks the cost against `limits` (and the available memory).
    pub fn check(&self, limits: &KdfLimits) -> Result<(), DiskError> {
        match self {
            Self::Pbkdf2 { iterations, .. } => {
                if *iterations == 0 {
                    return Err(super::invalid_header());
                }
                if *iterations > limits.pbkdf2_iterations {
                    return Err(refused(KDF_TOO_COSTLY));
                }
            }
            Self::Argon2 {
                passes,
                memory_kib,
                lanes,
                salt,
                ..
            } => {
                if *passes == 0
                    || *lanes == 0
                    || u64::from(*memory_kib) < 8 * u64::from(*lanes)
                    || salt.len() < 8
                {
                    return Err(super::invalid_header());
                }
                if *passes > limits.argon2_passes
                    || *lanes > limits.argon2_lanes
                    || *memory_kib > limits.argon2_memory_kib
                    || u64::from(*memory_kib) * u64::from(*passes) > limits.argon2_work
                {
                    return Err(refused(KDF_TOO_COSTLY));
                }
                if available_memory_kib()
                    .is_some_and(|available| u64::from(*memory_kib) > available)
                {
                    let size = crate::units::format_size_iec(u64::from(*memory_kib) * 1024);
                    return Err(super::refused_with(
                        // Translators: {size} is an amount of memory such as "2 GiB".
                        gettext("unlocking this encrypted volume needs {size} of memory, more than is available")
                            .fill(&[("size", &size)]),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Derives `out.len()` bytes from `password`. Check [`Kdf::check`] first.
    pub fn derive(
        &self,
        password: &[u8],
        out: &mut [u8],
        cancel: &CancelToken,
    ) -> Result<(), DiskError> {
        match self {
            Self::Pbkdf2 {
                hash,
                iterations,
                salt,
            } => pbkdf2(*hash, password, salt, *iterations, out, cancel),
            Self::Argon2 {
                id,
                passes,
                memory_kib,
                lanes,
                salt,
            } => {
                if cancel.is_cancelled() {
                    return Err(DiskError::Cancelled);
                }
                let algorithm = if *id {
                    argon2::Algorithm::Argon2id
                } else {
                    argon2::Algorithm::Argon2i
                };
                let params = argon2::Params::new(*memory_kib, *passes, *lanes, Some(out.len()))
                    .map_err(|_| super::invalid_header())?;
                argon2::Argon2::new(algorithm, argon2::Version::V0x13, params)
                    .hash_password_into(password, salt, out)
                    .map_err(|error| match error {
                        argon2::Error::OutOfMemory => refused(KDF_TOO_COSTLY),
                        _ => super::invalid_header(),
                    })?;
                if cancel.is_cancelled() {
                    out.zeroize();
                    return Err(DiskError::Cancelled);
                }
                Ok(())
            }
        }
    }
}

/// PBKDF2 with HMAC-`hash`, cancellable every [`CANCEL_CHECK`] rounds.
pub fn pbkdf2(
    hash: Hash,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    out: &mut [u8],
    cancel: &CancelToken,
) -> Result<(), DiskError> {
    match hash {
        Hash::Sha1 => pbkdf2_with::<Sha1>(password, salt, iterations, out, cancel),
        Hash::Sha256 => pbkdf2_with::<Sha256>(password, salt, iterations, out, cancel),
        Hash::Sha512 => pbkdf2_with::<Sha512>(password, salt, iterations, out, cancel),
    }
}

fn pbkdf2_with<D: EagerHash>(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    out: &mut [u8],
    cancel: &CancelToken,
) -> Result<(), DiskError> {
    let prf =
        <Hmac<D> as KeyInit>::new_from_slice(password).map_err(|_| refused(UNSUPPORTED_HASH))?;
    let len = <Hmac<D> as hmac::digest::OutputSizeUser>::output_size();
    for (index, chunk) in (1_u32..).zip(out.chunks_mut(len)) {
        let mut mac = prf.clone();
        mac.update(salt);
        mac.update(&index.to_be_bytes());
        let mut round = Zeroizing::new(mac.finalize().into_bytes().to_vec());
        let mut sum = round.clone();
        for count in 1..iterations {
            if count % CANCEL_CHECK == 0 && cancel.is_cancelled() {
                out.zeroize();
                return Err(DiskError::Cancelled);
            }
            let mut mac = prf.clone();
            mac.update(&round);
            let mut next = mac.finalize().into_bytes();
            round.copy_from_slice(&next);
            next.zeroize();
            for (sum, byte) in sum.iter_mut().zip(round.iter()) {
                *sum ^= byte;
            }
        }
        chunk.copy_from_slice(&sum[..chunk.len()]);
    }
    Ok(())
}

/// The diffusion of the AF splitter: each `hash`-sized block `i` of `data`
/// becomes the hash of the big-endian `i` and the block.
fn diffuse(hash: Hash, data: &mut [u8]) {
    let mut digest = Zeroizing::new(vec![0; hash.size()]);
    for (index, block) in (0_u32..).zip(data.chunks_mut(hash.size())) {
        hash.digest_into(&[&index.to_be_bytes(), block], &mut digest);
        block.copy_from_slice(&digest[..block.len()]);
    }
}

/// Merges the `stripes` stripes of `material` (each `key.len()` bytes) into
/// `key` (LUKS anti-forensic merge). `material` holds at least
/// `stripes * key.len()` bytes, and `stripes` is at least 1.
pub fn af_merge(hash: Hash, material: &[u8], stripes: usize, key: &mut [u8]) {
    let len = key.len();
    let mut buffer = Zeroizing::new(vec![0; len]);
    for stripe in material.chunks_exact(len).take(stripes.saturating_sub(1)) {
        for (byte, value) in buffer.iter_mut().zip(stripe) {
            *byte ^= value;
        }
        diffuse(hash, &mut buffer);
    }
    let last = material
        .chunks_exact(len)
        .nth(stripes.saturating_sub(1))
        .unwrap_or_default();
    for ((out, byte), value) in key.iter_mut().zip(buffer.iter()).zip(last) {
        *out = byte ^ value;
    }
}

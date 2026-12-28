//! The checksums of Btrfs: CRC-32C (the default), xxHash64, SHA-256 and
//! BLAKE2b-256, all verified. The same algorithm signs the superblock and
//! every tree block (the first 32 bytes of the block, over the rest of it)
//! and every data sector (in the checksum tree, see [`super::csum`]).
use blake2::Blake2b256;
use sha2::{Digest, Sha256};

/// The checksum algorithm of a file system (`csum_type` of the superblock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CsumType {
    Crc32c,
    XxHash64,
    Sha256,
    /// `BLAKE2b` with a 256-bit digest, unkeyed.
    Blake2b,
}

impl CsumType {
    pub fn from_raw(raw: u16) -> Option<Self> {
        match raw {
            0 => Some(Self::Crc32c),
            1 => Some(Self::XxHash64),
            2 => Some(Self::Sha256),
            3 => Some(Self::Blake2b),
            _ => None,
        }
    }

    /// The bytes of one checksum (in the checksum tree, one per sector).
    pub fn size(self) -> usize {
        match self {
            Self::Crc32c => 4,
            Self::XxHash64 => 8,
            Self::Sha256 | Self::Blake2b => 32,
        }
    }

    /// Whether the checksum `stored` (the first 32 bytes of a block, or one
    /// checksum of the checksum tree) matches `data`.
    pub fn verify(self, stored: &[u8], data: &[u8]) -> bool {
        let size = self.size();
        stored.get(..size) == Some(&self.compute(data)[..size])
    }

    /// The checksum of `data`, in the first [`CsumType::size`] bytes (the rest
    /// is zero), as Btrfs stores it.
    pub fn compute(self, data: &[u8]) -> [u8; 32] {
        let mut out = [0; 32];
        match self {
            Self::Crc32c => out[..4].copy_from_slice(&crc32c(data).to_le_bytes()),
            Self::XxHash64 => out[..8].copy_from_slice(&xxhash64(data).to_le_bytes()),
            Self::Sha256 => out.copy_from_slice(&Sha256::digest(data)),
            Self::Blake2b => out.copy_from_slice(&Blake2b256::digest(data)),
        }
        out
    }
}

/// The CRC-32C (Castagnoli) tables, reflected, for slicing by 8: table 0
/// is the byte-wise table, table `k` advances a byte by `k` more bytes of
/// zeros.
const CRC32C_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0; 256]; 8];
    let mut index = 0;
    while index < 256 {
        #[allow(clippy::cast_possible_truncation)]
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0x82F6_3B78
            };
            bit += 1;
        }
        tables[0][index] = crc;
        index += 1;
    }
    let mut index = 0;
    while index < 256 {
        let mut table = 1;
        while table < 8 {
            let previous = tables[table - 1][index];
            tables[table][index] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            table += 1;
        }
        index += 1;
    }
    tables
};

/// CRC-32C of `data` (initial value and final XOR all ones), eight bytes at
/// a time.
pub fn crc32c(data: &[u8]) -> u32 {
    !crc32c_update(!0, data)
}

/// The CRC-32C register `crc` advanced over `data`, without the initial and
/// final inversions (ext4 and jbd2 chain their checksums this way, starting
/// from a seed).
pub fn crc32c_update(crc: u32, data: &[u8]) -> u32 {
    let table = &CRC32C_TABLES;
    let mut crc = crc;
    let (words, rest) = data.as_chunks::<8>();
    for word in words {
        let low = u32::from_le_bytes([word[0], word[1], word[2], word[3]]) ^ crc;
        let high = u32::from_le_bytes([word[4], word[5], word[6], word[7]]);
        crc = table[7][(low & 0xFF) as usize]
            ^ table[6][((low >> 8) & 0xFF) as usize]
            ^ table[5][((low >> 16) & 0xFF) as usize]
            ^ table[4][(low >> 24) as usize]
            ^ table[3][(high & 0xFF) as usize]
            ^ table[2][((high >> 8) & 0xFF) as usize]
            ^ table[1][((high >> 16) & 0xFF) as usize]
            ^ table[0][(high >> 24) as usize];
    }
    for &byte in rest {
        crc = table[0][((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

const PRIME64_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME64_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME64_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME64_5: u64 = 0x27D4_EB2F_1656_67C5;

fn round(accumulator: u64, input: u64) -> u64 {
    accumulator
        .wrapping_add(input.wrapping_mul(PRIME64_2))
        .rotate_left(31)
        .wrapping_mul(PRIME64_1)
}

fn merge(accumulator: u64, value: u64) -> u64 {
    (accumulator ^ round(0, value))
        .wrapping_mul(PRIME64_1)
        .wrapping_add(PRIME64_4)
}

fn read64(bytes: &[u8]) -> u64 {
    let mut raw = [0; 8];
    raw.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(raw)
}

/// xxHash64 of `data` with seed 0.
pub fn xxhash64(data: &[u8]) -> u64 {
    let mut rest = data;
    let mut hash = if data.len() >= 32 {
        let mut v = [
            PRIME64_1.wrapping_add(PRIME64_2),
            PRIME64_2,
            0,
            0_u64.wrapping_sub(PRIME64_1),
        ];
        while rest.len() >= 32 {
            for (lane, value) in v.iter_mut().enumerate() {
                *value = round(*value, read64(&rest[lane * 8..]));
            }
            rest = &rest[32..];
        }
        let mut hash = v[0]
            .rotate_left(1)
            .wrapping_add(v[1].rotate_left(7))
            .wrapping_add(v[2].rotate_left(12))
            .wrapping_add(v[3].rotate_left(18));
        for value in v {
            hash = merge(hash, value);
        }
        hash
    } else {
        PRIME64_5
    };
    hash = hash.wrapping_add(data.len() as u64);
    while rest.len() >= 8 {
        hash = (hash ^ round(0, read64(rest)))
            .rotate_left(27)
            .wrapping_mul(PRIME64_1)
            .wrapping_add(PRIME64_4);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        let value = u64::from(u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]));
        hash = (hash ^ value.wrapping_mul(PRIME64_1))
            .rotate_left(23)
            .wrapping_mul(PRIME64_2)
            .wrapping_add(PRIME64_3);
        rest = &rest[4..];
    }
    for &byte in rest {
        hash = (hash ^ u64::from(byte).wrapping_mul(PRIME64_5))
            .rotate_left(11)
            .wrapping_mul(PRIME64_1);
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(PRIME64_2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(PRIME64_3);
    hash ^ (hash >> 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_matches_the_reference_values() {
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(&[0; 32]), 0x8A91_36AA);
        // Every length around the eight-byte words.
        let data: Vec<u8> = (0..40_u8).map(|byte| byte.wrapping_mul(37)).collect();
        for len in 0..data.len() {
            let mut crc = !0_u32;
            for &byte in &data[..len] {
                crc = CRC32C_TABLES[0][((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
            }
            assert_eq!(crc32c(&data[..len]), !crc, "{len}");
        }
    }

    #[test]
    fn xxhash64_matches_the_reference_values() {
        assert_eq!(xxhash64(b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxhash64(b"a"), 0xD24E_C4F1_A98C_6E5B);
        assert_eq!(xxhash64(b"abc"), 0x44BC_2CF5_AD77_0999);
        assert_eq!(
            xxhash64(b"Nobody inspects the spammish repetition"),
            0xFBCE_A83C_8A37_8BF1
        );
    }

    #[test]
    fn every_type_verifies_what_it_computes() {
        let data = b"some block of metadata, long enough to need several rounds of xxhash";
        for kind in [
            CsumType::Crc32c,
            CsumType::XxHash64,
            CsumType::Sha256,
            CsumType::Blake2b,
        ] {
            let stored = kind.compute(data);
            assert!(kind.verify(&stored, data), "{kind:?}");
            assert!(!kind.verify(&stored, b"other data"), "{kind:?}");
            assert!(!kind.verify(&stored[..kind.size() - 1], data), "{kind:?}");
        }
        assert_eq!(CsumType::from_raw(4), None);
    }

    #[test]
    fn blake2b_matches_the_reference_value() {
        // BLAKE2b-256 of "abc" (RFC 7693 parameters, 32-byte digest).
        assert_eq!(
            CsumType::Blake2b.compute(b"abc"),
            [
                0xBD, 0xDD, 0x81, 0x3C, 0x63, 0x42, 0x39, 0x72, 0x31, 0x71, 0xEF, 0x3F, 0xEE, 0x98,
                0x57, 0x9B, 0x94, 0x96, 0x4E, 0x3B, 0xB1, 0xCB, 0x3E, 0x42, 0x72, 0x62, 0xC8, 0xC0,
                0x68, 0xD5, 0x23, 0x19,
            ]
        );
    }
}

//! The folder name hashes of ext (`fs/ext4/hash.c`): the legacy hash,
//! half MD4 and TEA, each in a signed and an unsigned variant (how the
//! bytes of a name are widened: as `signed char` or `unsigned char`). The
//! kernel puts them in the no-key names of encrypted folders, so a reader
//! that lists such a folder without its key needs them to show the same
//! names. `SipHash` (encrypted and casefolded folders) needs the key; those
//! folders store the hash in each entry instead.
//!
//! The work is linear in the length of the name (at most 64 KiB).

/// `s_def_hash_version` and the hash version of an htree root.
const LEGACY: u8 = 0;
const HALF_MD4: u8 = 1;
const TEA: u8 = 2;
const LEGACY_UNSIGNED: u8 = 3;
const HALF_MD4_UNSIGNED: u8 = 4;
const TEA_UNSIGNED: u8 = 5;

/// The hash and minor hash the kernel puts first in a no-key name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DirHash {
    pub hash: u32,
    pub minor: u32,
}

/// The hash version a folder is hashed with: `version` (of the superblock or
/// of the folder's htree root), unsigned if the volume says so
/// (`EXT2_FLAGS_UNSIGNED_HASH`), as the kernel's `s_hash_unsigned` adds.
pub(super) fn effective_version(version: u8, unsigned: bool) -> u8 {
    if unsigned && version <= TEA {
        version + 3
    } else {
        version
    }
}

/// The hash of `name` with `version` (an effective version) and `seed`
/// (`s_hash_seed`; all zeros means the default seed), as `__ext4fs_dirhash`
/// computes it; `None` for a version it cannot compute without a key
/// (`SipHash`) or one it does not know.
pub(super) fn dirhash(name: &[u8], version: u8, seed: [u32; 4]) -> Option<DirHash> {
    let mut buf = if seed.iter().any(|&word| word != 0) {
        seed
    } else {
        [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476]
    };
    let (hash, minor) = match version {
        LEGACY | LEGACY_UNSIGNED => (legacy(name, version == LEGACY_UNSIGNED), 0),
        HALF_MD4 | HALF_MD4_UNSIGNED => {
            let unsigned = version == HALF_MD4_UNSIGNED;
            let mut rest = name;
            while !rest.is_empty() {
                half_md4(&mut buf, &words::<8>(rest, unsigned));
                rest = rest.get(32..).unwrap_or_default();
            }
            (buf[1], buf[2])
        }
        TEA | TEA_UNSIGNED => {
            let unsigned = version == TEA_UNSIGNED;
            let mut rest = name;
            while !rest.is_empty() {
                tea(&mut buf, &words::<4>(rest, unsigned));
                rest = rest.get(16..).unwrap_or_default();
            }
            (buf[0], buf[1])
        }
        _ => return None,
    };
    let mut hash = hash & !1;
    // EXT4_HTREE_EOF_32BIT << 1 is reserved.
    if hash == 0x7fff_ffff << 1 {
        hash = (0x7fff_ffff - 1) << 1;
    }
    Some(DirHash { hash, minor })
}

/// A byte of a name widened as `signed char` or `unsigned char` would be.
fn widen(byte: u8, unsigned: bool) -> u32 {
    if unsigned {
        u32::from(byte)
    } else {
        // Sign extension, as C's (int)(signed char).
        i32::from(i8::from_ne_bytes([byte])).cast_unsigned()
    }
}

/// The kernel's legacy hash (`dx_hack_hash_signed`/`_unsigned`).
fn legacy(name: &[u8], unsigned: bool) -> u32 {
    let (mut hash0, mut hash1) = (0x12a3_fe2d_u32, 0x37ab_e8f9_u32);
    for &byte in name {
        let mut hash = hash1.wrapping_add(hash0 ^ widen(byte, unsigned).wrapping_mul(7_152_373));
        if hash & 0x8000_0000 != 0 {
            hash = hash.wrapping_sub(0x7fff_ffff);
        }
        hash1 = hash0;
        hash0 = hash;
    }
    hash0 << 1
}

/// `str2hashbuf`: the first `N * 4` bytes of `rest` (the name from the
/// current chunk on) as `N` words, padded with a word made of the length of
/// `rest`.
fn words<const N: usize>(rest: &[u8], unsigned: bool) -> [u32; N] {
    // The kernel's length is an int; names are at most 64 KiB, so only the
    // low bits matter and they are what C keeps too.
    let len = u32::try_from(rest.len()).unwrap_or(u32::MAX);
    let mut pad = len | (len << 8);
    pad |= pad << 16;
    let mut out = [pad; N];
    let mut val = pad;
    let mut filled = 0;
    for (index, &byte) in rest.iter().take(N * 4).enumerate() {
        val = widen(byte, unsigned).wrapping_add(val << 8);
        if index % 4 == 3 {
            out[filled] = val;
            filled += 1;
            val = pad;
        }
    }
    if filled < N {
        out[filled] = val;
    }
    out
}

/// One step of MD4: `a` mixed with `f(b, c, d)` and `x`, rotated by `s`.
fn md4_step(f: fn(u32, u32, u32) -> u32, a: u32, bcd: [u32; 3], x: u32, s: u32) -> u32 {
    a.wrapping_add(f(bcd[0], bcd[1], bcd[2]))
        .wrapping_add(x)
        .rotate_left(s)
}

/// MD4's selection, majority and parity functions.
fn select(x: u32, y: u32, z: u32) -> u32 {
    z ^ (x & (y ^ z))
}
fn majority(x: u32, y: u32, z: u32) -> u32 {
    (x & y).wrapping_add((x ^ y) & z)
}
fn parity(x: u32, y: u32, z: u32) -> u32 {
    x ^ y ^ z
}

/// The kernel's `half_md4_transform`: three rounds of eight steps, each
/// round with its function, constant, word order and shifts.
fn half_md4(buf: &mut [u32; 4], input: &[u32; 8]) {
    const K2: u32 = 0o13_240_474_631;
    const K3: u32 = 0o15_666_365_641;
    type Round = (fn(u32, u32, u32) -> u32, u32, [usize; 8], [u32; 4]);
    const ROUNDS: [Round; 3] = [
        (select, 0, [0, 1, 2, 3, 4, 5, 6, 7], [3, 7, 11, 19]),
        (majority, K2, [1, 3, 5, 7, 0, 2, 4, 6], [3, 5, 9, 13]),
        (parity, K3, [3, 7, 2, 6, 1, 5, 0, 4], [3, 9, 11, 15]),
    ];
    // a, b, c, d of the C code; each step updates one of them, in the order
    // a, d, c, b, from the other three.
    let mut state = *buf;
    for (function, constant, order, shifts) in ROUNDS {
        for (step, &at) in order.iter().enumerate() {
            let x = input[at].wrapping_add(constant);
            let shift = shifts[step % 4];
            let target = [0, 3, 2, 1][step % 4];
            let others = [
                state[(target + 1) % 4],
                state[(target + 2) % 4],
                state[(target + 3) % 4],
            ];
            state[target] = md4_step(function, state[target], others, x, shift);
        }
    }
    for (word, added) in buf.iter_mut().zip(state) {
        *word = word.wrapping_add(added);
    }
}

/// The kernel's `TEA_transform` (16 rounds).
fn tea(buf: &mut [u32; 4], input: &[u32; 4]) {
    const DELTA: u32 = 0x9E37_79B9;
    let (mut sum, mut b0, mut b1) = (0_u32, buf[0], buf[1]);
    let [a, b, c, d] = *input;
    for _ in 0..16 {
        sum = sum.wrapping_add(DELTA);
        b0 = b0.wrapping_add(
            ((b1 << 4).wrapping_add(a)) ^ b1.wrapping_add(sum) ^ ((b1 >> 5).wrapping_add(b)),
        );
        b1 = b1.wrapping_add(
            ((b0 << 4).wrapping_add(c)) ^ b0.wrapping_add(sum) ^ ((b0 >> 5).wrapping_add(d)),
        );
    }
    buf[0] = buf[0].wrapping_add(b0);
    buf[1] = buf[1].wrapping_add(b1);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: [u32; 4] = [0x4f1e_2d8c, 0x6d4c_5b3a, 0x2131_7f9e, 0x6554_4332];

    fn name(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| u8::try_from((i * 37 + 200) % 256).unwrap())
            .collect()
    }

    #[test]
    fn hashes_match_the_kernel_algorithm() {
        // Computed by a transcription of fs/ext4/hash.c whose hashes give
        // the no-key names Linux 7.3 lists for the `fscrypt-kernel-*`
        // fixtures (`fscrypt_tests::no_key_names_equal_the_kernels`).
        for (version, len, seed, hash, minor) in VECTORS {
            let found = dirhash(&name(*len), *version, *seed).unwrap();
            assert_eq!(
                (found.hash, found.minor),
                (*hash, *minor),
                "version {version}, {len} bytes"
            );
        }
    }

    #[test]
    fn versions_without_a_keyless_hash_are_none() {
        // SipHash (6) and unknown versions.
        for version in [6, 7, 0xff] {
            assert_eq!(dirhash(b"name", version, SEED), None);
        }
        assert_eq!(effective_version(HALF_MD4, true), HALF_MD4_UNSIGNED);
        assert_eq!(effective_version(6, true), 6);
        assert_eq!(effective_version(TEA_UNSIGNED, false), TEA_UNSIGNED);
    }

    #[test]
    fn every_length_is_bounded_and_never_panics() {
        for version in 0..=6 {
            for len in [0, 1, 3, 4, 15, 16, 17, 31, 32, 33, 255, 65_535] {
                let found = dirhash(&name(len), version, [0; 4]);
                if let Some(found) = found {
                    assert_eq!(found.hash & 1, 0);
                    assert_ne!(found.hash, 0xffff_fffe);
                }
            }
        }
    }

    proptest::proptest! {
        /// Any name, version and seed: no panic, and a hash the kernel could
        /// give (even, not the end-of-folder mark).
        #[test]
        fn any_input_hashes_within_bounds(
            name in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..600),
            version in proptest::prelude::any::<u8>(),
            seed in proptest::prelude::any::<[u32; 4]>(),
        ) {
            if let Some(found) = dirhash(&name, version, seed) {
                proptest::prop_assert_eq!(found.hash & 1, 0);
                proptest::prop_assert_ne!(found.hash, 0xffff_fffe);
            }
        }
    }

    /// (version, name length, seed, hash, minor hash).
    const VECTORS: &[(u8, usize, [u32; 4], u32, u32)] = &[
        (0, 0, SEED, 0x2547_fc5a, 0x0000_0000),
        (0, 5, SEED, 0x1774_5caa, 0x0000_0000),
        (0, 33, SEED, 0x05cf_538c, 0x0000_0000),
        (0, 200, SEED, 0x93a8_08c2, 0x0000_0000),
        (1, 0, SEED, 0x6d4c_5b3a, 0x2131_7f9e),
        (1, 5, SEED, 0xc8d8_f47e, 0xeaeb_6201),
        (1, 33, SEED, 0xf613_33da, 0x1470_7627),
        (1, 200, SEED, 0x90cb_87ba, 0x0d0e_3e4c),
        (2, 0, SEED, 0x4f1e_2d8c, 0x6d4c_5b3a),
        (2, 5, SEED, 0xc406_f106, 0x8b1b_bd71),
        (2, 33, SEED, 0x2460_757e, 0x38fe_c2cf),
        (2, 200, SEED, 0xff29_4656, 0x7deb_f7f5),
        (3, 0, SEED, 0x2547_fc5a, 0x0000_0000),
        (3, 5, SEED, 0xef88_d0a6, 0x0000_0000),
        (3, 33, SEED, 0x7381_d58e, 0x0000_0000),
        (3, 200, SEED, 0xf319_7a98, 0x0000_0000),
        (4, 0, SEED, 0x6d4c_5b3a, 0x2131_7f9e),
        (4, 5, SEED, 0x8be2_a228, 0x6091_9c44),
        (4, 33, SEED, 0x52fd_7212, 0xf1f3_268d),
        (4, 200, SEED, 0x8717_587a, 0xb47b_3ce5),
        (5, 0, SEED, 0x4f1e_2d8c, 0x6d4c_5b3a),
        (5, 5, SEED, 0x437f_46dc, 0xea0b_905f),
        (5, 33, SEED, 0xf28b_4ed2, 0xbadb_1447),
        (5, 200, SEED, 0x7ae1_00b6, 0x7945_8606),
        (0, 0, [0; 4], 0x2547_fc5a, 0x0000_0000),
        (0, 5, [0; 4], 0x1774_5caa, 0x0000_0000),
        (0, 33, [0; 4], 0x05cf_538c, 0x0000_0000),
        (0, 200, [0; 4], 0x93a8_08c2, 0x0000_0000),
        (1, 0, [0; 4], 0xefcd_ab88, 0x98ba_dcfe),
        (1, 5, [0; 4], 0x5f55_6242, 0x7101_4f72),
        (1, 33, [0; 4], 0xbf44_0564, 0x5a6d_031c),
        (1, 200, [0; 4], 0x5b8b_f9a6, 0xa614_9600),
        (2, 0, [0; 4], 0x6745_2300, 0xefcd_ab89),
        (2, 5, [0; 4], 0x71e8_14d4, 0x1c3c_d140),
        (2, 33, [0; 4], 0xba6a_bc32, 0xe878_1f51),
        (2, 200, [0; 4], 0xfee0_0242, 0xe346_4de5),
        (3, 0, [0; 4], 0x2547_fc5a, 0x0000_0000),
        (3, 5, [0; 4], 0xef88_d0a6, 0x0000_0000),
        (3, 33, [0; 4], 0x7381_d58e, 0x0000_0000),
        (3, 200, [0; 4], 0xf319_7a98, 0x0000_0000),
        (4, 0, [0; 4], 0xefcd_ab88, 0x98ba_dcfe),
        (4, 5, [0; 4], 0x1307_ade8, 0x72e1_6d25),
        (4, 33, [0; 4], 0xbc74_a3f0, 0xab56_6c25),
        (4, 200, [0; 4], 0xe43b_8baa, 0x6bae_b1bf),
        (5, 0, [0; 4], 0x6745_2300, 0xefcd_ab89),
        (5, 5, [0; 4], 0xed71_e3be, 0xebf2_b46d),
        (5, 33, [0; 4], 0xadd9_b2f8, 0x7856_07ed),
        (5, 200, [0; 4], 0x3b5f_0f1c, 0x2469_3579),
    ];
}

//! Parity math of RAID 4, 5 and 6, shared by the LVM raid segments
//! (`lvm/raid.rs`) and Btrfs RAID5/RAID6 chunks (`btrfs/raid56.rs`).
//!
//! A row (a "full stripe") holds data blocks `D0 … Dn-1` of one length, the
//! parity `P = D0 ^ D1 ^ …` and, for RAID 6, the Reed–Solomon syndrome
//! `Q = g^w0·D0 ^ g^w1·D1 ^ …` over GF(2^8) with the polynomial `0x11d` and
//! the generator `g = 2`, as Linux's `lib/raid6` computes it; `wi` is the
//! weight of data block `i` (its slot in the syndrome order of the layout).
//! [`rebuild`] recovers one lost data block from P or from Q, and two from P
//! and Q (the algebra of H. Peter Anvin's "The mathematics of RAID-6").

/// Exponentials and logarithms of GF(2^8) with the polynomial `0x11d`.
const GF: ([u8; 512], [u8; 256]) = {
    let mut exp = [0_u8; 512];
    let mut log = [0_u8; 256];
    let mut value: u16 = 1;
    let mut power = 0;
    while power < 255 {
        // Below 0x100 (reduced below), and below 255: the casts keep it.
        #[allow(clippy::cast_possible_truncation)]
        {
            exp[power] = value as u8;
            exp[power + 255] = value as u8;
            log[value as usize] = power as u8;
        }
        value <<= 1;
        if value & 0x100 != 0 {
            value ^= 0x11d;
        }
        power += 1;
    }
    (exp, log)
};

pub fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    GF.0[GF.1[a as usize] as usize + GF.1[b as usize] as usize]
}

/// The inverse of a non-zero element (0 for 0).
pub fn gf_inv(a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    GF.0[255 - GF.1[a as usize] as usize]
}

/// The generator 2 to the power `power`.
pub fn gf_pow(power: usize) -> u8 {
    GF.0[power % 255]
}

/// `target ^= source`, byte by byte (over the shorter of the two).
pub fn xor_into(target: &mut [u8], source: &[u8]) {
    for (byte, other) in target.iter_mut().zip(source) {
        *byte ^= other;
    }
}

/// `target ^= factor · source` in GF(2^8).
pub fn mul_xor_into(target: &mut [u8], source: &[u8], factor: u8) {
    if factor == 0 {
        return;
    }
    for (byte, other) in target.iter_mut().zip(source) {
        *byte ^= gf_mul(*other, factor);
    }
}

/// `target = factor · target` in GF(2^8).
fn scale(target: &mut [u8], factor: u8) {
    for byte in target {
        *byte = gf_mul(*byte, factor);
    }
}

/// One data block of a row: its syndrome weight and its bytes, `None` when
/// it is lost (missing, unreadable or damaged).
#[derive(Clone, Copy, Debug)]
pub struct Block<'a> {
    pub weight: usize,
    pub bytes: Option<&'a [u8]>,
}

/// Rebuilds the data block `target` of a row into `out` (as long as every
/// block): from P when it is the only data block lost, else from Q when it is
/// the only one lost and P is lost too, else from P and Q when exactly two
/// are lost. `blocks[target].bytes` is never used (the caller marks it lost).
/// `false` when the row cannot rebuild it (more blocks lost than its parity
/// covers, or `target` is not a lost block of `blocks`). Blocks of another
/// length than `out` are not used: such a row cannot rebuild anything.
pub fn rebuild(
    blocks: &[Block<'_>],
    p: Option<&[u8]>,
    q: Option<&[u8]>,
    target: usize,
    out: &mut [u8],
) -> bool {
    let len = out.len();
    let fits = |bytes: Option<&[u8]>| bytes.is_none_or(|bytes| bytes.len() == len);
    if !fits(p) || !fits(q) || blocks.iter().any(|block| !fits(block.bytes)) {
        return false;
    }
    let lost: Vec<usize> = (0..blocks.len())
        .filter(|&index| index == target || blocks[index].bytes.is_none())
        .collect();
    if !lost.contains(&target) {
        return false;
    }
    let lost_ref = &lost;
    let present = || {
        blocks
            .iter()
            .enumerate()
            .filter(move |(index, _)| !lost_ref.contains(index))
            .filter_map(|(_, block)| Some((block.weight, block.bytes?)))
    };
    match (lost.as_slice(), p, q) {
        // One data block lost: P and the others.
        ([_], Some(p), _) => {
            out.copy_from_slice(p);
            for (_, bytes) in present() {
                xor_into(out, bytes);
            }
            true
        }
        // One data block and P lost: Q and the others.
        ([_], None, Some(q)) => {
            out.copy_from_slice(q);
            for (weight, bytes) in present() {
                mul_xor_into(out, bytes, gf_pow(weight));
            }
            scale(out, gf_inv(gf_pow(blocks[target].weight)));
            true
        }
        // Two data blocks lost: P and Q.
        ([first, second], Some(p), Some(q)) => {
            let (first, second) = (*first, *second);
            let (ga, gb) = (gf_pow(blocks[first].weight), gf_pow(blocks[second].weight));
            if ga == gb {
                // Two blocks of one weight: the syndrome cannot tell them apart.
                return false;
            }
            // pxy = Dx ^ Dy, qxy = g^a·Dx ^ g^b·Dy.
            let mut pxy = p.to_vec();
            let mut qxy = q.to_vec();
            for (weight, bytes) in present() {
                xor_into(&mut pxy, bytes);
                mul_xor_into(&mut qxy, bytes, gf_pow(weight));
            }
            // Dx = (qxy ^ g^b·pxy) / (g^a ^ g^b); Dy = pxy ^ Dx.
            mul_xor_into(&mut qxy, &pxy, gb);
            scale(&mut qxy, gf_inv(ga ^ gb));
            if target == first {
                out.copy_from_slice(&qxy);
            } else {
                out.copy_from_slice(&pxy);
                xor_into(out, &qxy);
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn galois_field_arithmetic_is_raid6s() {
        assert_eq!(gf_mul(2, 0x80), 0x1d);
        assert_eq!(gf_pow(8), 0x1d);
        for value in 1..=255_u8 {
            assert_eq!(gf_mul(value, gf_inv(value)), 1);
        }
        assert_eq!(gf_mul(0, 7), 0);
        assert_eq!(gf_inv(0), 0);
    }

    /// P and Q of `data` with the weights `weights`.
    fn syndromes(data: &[Vec<u8>], weights: &[usize]) -> (Vec<u8>, Vec<u8>) {
        let len = data[0].len();
        let (mut p, mut q) = (vec![0; len], vec![0; len]);
        for (bytes, &weight) in data.iter().zip(weights) {
            xor_into(&mut p, bytes);
            mul_xor_into(&mut q, bytes, gf_pow(weight));
        }
        (p, q)
    }

    /// Q by Horner's rule over data in syndrome order, as `lib/raid6` does:
    /// `Q = (((Dn-1)·2 ^ Dn-2)·2 ^ …)·2 ^ D0`.
    fn horner(data: &[Vec<u8>]) -> Vec<u8> {
        let mut q = data[data.len() - 1].clone();
        for bytes in data.iter().rev().skip(1) {
            scale(&mut q, 2);
            xor_into(&mut q, bytes);
        }
        q
    }

    #[test]
    fn rows_that_lose_too_much_are_not_rebuilt() {
        let data = [vec![1_u8, 2], vec![3, 4], vec![5, 6]];
        let (p, q) = syndromes(&data, &[0, 1, 2]);
        let blocks = |lost: &[usize]| -> Vec<Block<'_>> {
            data.iter()
                .enumerate()
                .map(|(index, bytes)| Block {
                    weight: index,
                    bytes: (!lost.contains(&index)).then_some(bytes.as_slice()),
                })
                .collect()
        };
        let mut out = [0; 2];
        // Three lost, two lost without Q, one lost without P or Q.
        assert!(!rebuild(
            &blocks(&[0, 1, 2]),
            Some(&p),
            Some(&q),
            0,
            &mut out
        ));
        assert!(!rebuild(&blocks(&[0, 1]), Some(&p), None, 0, &mut out));
        assert!(!rebuild(&blocks(&[0, 1]), None, Some(&q), 1, &mut out));
        assert!(!rebuild(&blocks(&[0]), None, None, 0, &mut out));
        // A block of another length, or a target that is not in the row.
        assert!(!rebuild(&blocks(&[0]), Some(&p[..1]), None, 0, &mut out));
        assert!(!rebuild(&blocks(&[0]), Some(&p), None, 7, &mut out));
        // The same weight twice.
        let mut same = blocks(&[0, 1]);
        same[1].weight = 255;
        assert!(!rebuild(&same, Some(&p), Some(&q), 0, &mut out));
        assert!(rebuild(&blocks(&[]), Some(&p), None, 2, &mut out));
        assert_eq!(out, [5, 6]);
    }

    proptest! {
        #[test]
        fn any_one_or_two_erasures_are_rebuilt(
            data in (2_usize..8, 1_usize..64).prop_flat_map(|(count, len)| {
                proptest::collection::vec(proptest::collection::vec(any::<u8>(), len), count)
            }),
            first in 0_usize..8,
            second in 0_usize..8,
            parity_lost in 0_u8..3,
        ) {
            let count = data.len();
            let (first, second) = (first % count, second % count);
            let weights: Vec<usize> = (0..count).collect();
            let (p, q) = syndromes(&data, &weights);
            prop_assert_eq!(&q, &horner(&data));
            let lost = [first, second];
            let blocks: Vec<Block<'_>> = data
                .iter()
                .enumerate()
                .map(|(index, bytes)| Block {
                    weight: index,
                    bytes: (!lost.contains(&index)).then_some(bytes.as_slice()),
                })
                .collect();
            for &target in &lost {
                let mut out = vec![0; data[0].len()];
                if first == second {
                    // One erasure: from P, from Q alone, from both.
                    let (p, q) = match parity_lost {
                        0 => (Some(p.as_slice()), None),
                        1 => (None, Some(q.as_slice())),
                        _ => (Some(p.as_slice()), Some(q.as_slice())),
                    };
                    prop_assert!(rebuild(&blocks, p, q, target, &mut out));
                } else {
                    prop_assert!(rebuild(&blocks, Some(&p), Some(&q), target, &mut out));
                }
                prop_assert_eq!(&out, &data[target]);
            }
        }

        #[test]
        fn shuffled_weights_rebuild_too(
            data in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 16), 2..6),
            offset in 0_usize..300,
        ) {
            // Weights of a rotating layout: distinct, not from 0.
            let weights: Vec<usize> = (0..data.len()).map(|index| (index + offset) % 255).collect();
            let (p, q) = syndromes(&data, &weights);
            let blocks: Vec<Block<'_>> = weights
                .iter()
                .zip(&data)
                .enumerate()
                .map(|(index, (&weight, bytes))| Block {
                    weight,
                    bytes: (index > 1).then_some(bytes.as_slice()),
                })
                .collect();
            let mut out = vec![0; 16];
            prop_assert!(rebuild(&blocks, Some(&p), Some(&q), 1, &mut out));
            prop_assert_eq!(&out, &data[1]);
        }
    }
}

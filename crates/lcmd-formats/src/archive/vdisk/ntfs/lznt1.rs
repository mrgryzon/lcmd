//! LZNT1 decompression ([MS-XCA] section 2.5), as NTFS stores compressed
//! files: one compression unit at a time.
//!
//! A compressed unit is a sequence of chunks. Each starts with a 16-bit
//! header: the low 12 bits are the size of the chunk's data minus one, bits
//! 12 to 14 the signature 3, and bit 15 says whether the data is compressed.
//! A zero header ends the unit. Every chunk stands for 4 KiB of the unit:
//! a stored chunk is copied, a compressed one is a series of flag bytes, each
//! followed by eight items (bit 0 first): a literal byte (flag bit clear) or
//! a 16-bit back-reference (set) into the bytes the chunk produced so far.
//! How the back-reference splits into offset and length depends on how much
//! the chunk has produced: the more bytes lie behind, the more bits the
//! offset takes (4 to 12), the rest are the length minus 3. A chunk that
//! produces less than 4 KiB is followed by zeros up to its 4 KiB, as are the
//! chunks missing at the end of a unit (the end of a file), as NTFS does.
//!
//! The input is hostile: the output never grows past the unit it fills,
//! every chunk size is checked against the input left, every back-reference
//! against the bytes the chunk has produced, and nothing panics.

/// The bytes of a unit one chunk stands for.
pub(crate) const CHUNK: usize = 4096;

/// Header bits: the size of the chunk's data minus one, the signature, the
/// compressed flag.
const SIZE_MASK: u16 = 0x0FFF;
const SIGNATURE_MASK: u16 = 0x7000;
const SIGNATURE: u16 = 0x3000;
const COMPRESSED: u16 = 0x8000;

const DAMAGED: &str = crate::n_!("an NTFS compressed file is damaged");

/// Decompresses the compression unit `input` (its clusters as stored) into
/// `out`, which is as long as the unit: each chunk fills the next 4 KiB of it,
/// and what no chunk fills is zeroed. Chunks past the end of `out` are
/// ignored; a damaged chunk is an error.
pub(crate) fn decompress_unit(input: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    let mut at = 0;
    let mut filled = 0;
    while filled < out.len() {
        let Some(header) = input.get(at..at + 2) else {
            break;
        };
        let header = u16::from_le_bytes([header[0], header[1]]);
        if header == 0 {
            break;
        }
        if header & SIGNATURE_MASK != SIGNATURE {
            return Err(DAMAGED);
        }
        let size = usize::from(header & SIZE_MASK) + 1;
        let data = input.get(at + 2..at + 2 + size).ok_or(DAMAGED)?;
        at += 2 + size;
        let slot_len = (out.len() - filled).min(CHUNK);
        let slot = &mut out[filled..filled + slot_len];
        let produced = if header & COMPRESSED == 0 {
            let stored = slot.get_mut(..data.len()).ok_or(DAMAGED)?;
            stored.copy_from_slice(data);
            data.len()
        } else {
            decompress_chunk(data, slot)?
        };
        slot[produced..].fill(0);
        filled += slot_len;
    }
    out[filled..].fill(0);
    Ok(())
}

/// Decompresses the data of one compressed chunk into `out` (at most 4 KiB)
/// and returns the bytes produced.
fn decompress_chunk(data: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    let mut at = 0;
    let mut produced = 0;
    while let Some(&flags) = data.get(at) {
        at += 1;
        for bit in 0..8 {
            if at >= data.len() {
                return Ok(produced);
            }
            if flags >> bit & 1 == 0 {
                *out.get_mut(produced).ok_or(DAMAGED)? = data[at];
                produced += 1;
                at += 1;
                continue;
            }
            let token = data.get(at..at + 2).ok_or(DAMAGED)?;
            let token = u16::from_le_bytes([token[0], token[1]]);
            at += 2;
            let (offset, length) = split(token, produced);
            if offset > produced {
                return Err(DAMAGED);
            }
            let end = produced.checked_add(length).ok_or(DAMAGED)?;
            if end > out.len() {
                return Err(DAMAGED);
            }
            // Byte by byte: the source may overlap what is being written.
            for index in produced..end {
                out[index] = out[index - offset];
            }
            produced = end;
        }
    }
    Ok(produced)
}

/// The offset (1 to 4096) and length (3 or more) of the back-reference
/// `token` written when the chunk had produced `produced` bytes: the offset
/// takes as many high bits as it needs to reach the start of the chunk (at
/// least 4, at most 12).
fn split(token: u16, produced: usize) -> (usize, usize) {
    let mut offset_bits = 4_u32;
    while offset_bits < 12 && (1_usize << offset_bits) < produced {
        offset_bits += 1;
    }
    let length_bits = 16 - offset_bits;
    let length = usize::from(token & ((1 << length_bits) - 1)) + 3;
    let offset = usize::from(token >> length_bits) + 1;
    (offset, length)
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::*;

    /// A simple LZNT1 compressor for the tests: greedy matches, at most
    /// `CHUNK` bytes per chunk; a chunk that does not shrink is stored.
    pub(crate) fn compress(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in data.chunks(CHUNK) {
            let packed = compress_chunk(chunk);
            if packed.len() < chunk.len() {
                let header = COMPRESSED | SIGNATURE | (packed.len() as u16 - 1);
                out.extend_from_slice(&header.to_le_bytes());
                out.extend_from_slice(&packed);
            } else {
                let header = SIGNATURE | (chunk.len() as u16 - 1);
                out.extend_from_slice(&header.to_le_bytes());
                out.extend_from_slice(chunk);
            }
        }
        out
    }

    fn compress_chunk(chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < chunk.len() {
            let flags_at = out.len();
            out.push(0);
            for bit in 0..8 {
                if at >= chunk.len() {
                    break;
                }
                let (max_offset, max_length) = {
                    let mut offset_bits = 4;
                    while offset_bits < 12 && (1 << offset_bits) < at {
                        offset_bits += 1;
                    }
                    (1 << offset_bits, (1 << (16 - offset_bits)) - 1 + 3)
                };
                let mut best = (0, 0);
                // Near offsets and the farthest one: enough for the tests.
                let far = max_offset.min(at);
                for offset in (1..=far.min(256)).chain([far].into_iter().filter(|&far| far > 256)) {
                    let mut length = 0;
                    while length < max_length
                        && at + length < chunk.len()
                        && chunk[at + length] == chunk[at + length - offset]
                    {
                        length += 1;
                    }
                    if length > best.1 {
                        best = (offset, length);
                    }
                }
                if best.1 >= 3 {
                    let length_bits = 16 - (max_offset as u32).trailing_zeros();
                    let token = ((best.0 - 1) << length_bits) | (best.1 - 3);
                    out.extend_from_slice(&(token as u16).to_le_bytes());
                    out[flags_at] |= 1 << bit;
                    at += best.1;
                } else {
                    out.push(chunk[at]);
                    at += 1;
                }
            }
        }
        out
    }

    fn decompress(input: &[u8], len: usize) -> Result<Vec<u8>, &'static str> {
        let mut out = vec![0xAA; len];
        decompress_unit(input, &mut out)?;
        Ok(out)
    }

    fn text(len: usize) -> Vec<u8> {
        (0..)
            .flat_map(|n: u32| format!("line {n:05} of some text\n").into_bytes())
            .take(len)
            .collect()
    }

    #[test]
    fn hand_built_chunks_decompress() {
        // Literals "abc", then a back-reference of offset 3 and length 9
        // that overlaps what it writes.
        let mut chunk = vec![0b0000_1000, b'a', b'b', b'c'];
        // 3 bytes produced: 4 offset bits, 12 length bits.
        chunk.extend_from_slice(&(((3 - 1) << 12 | (9 - 3)) as u16).to_le_bytes());
        let mut input = (COMPRESSED | SIGNATURE | (chunk.len() as u16 - 1))
            .to_le_bytes()
            .to_vec();
        input.extend(chunk);
        let out = decompress(&input, CHUNK).unwrap();
        assert_eq!(&out[..12], b"abcabcabcabc");
        assert!(out[12..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn compressed_and_stored_chunks_round_trip() {
        let data = text(3 * CHUNK + 100);
        let packed = compress(&data);
        assert!(packed.len() < data.len() / 2);
        let out = decompress(&packed, 4 * CHUNK).unwrap();
        assert_eq!(&out[..data.len()], data.as_slice());
        assert!(out[data.len()..].iter().all(|&byte| byte == 0));
        // Bytes that do not compress are stored.
        let mut state = 1_u64;
        let noise: Vec<u8> = (0..CHUNK)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        let packed = compress(&noise);
        assert_eq!(packed.len(), CHUNK + 2);
        assert_eq!(decompress(&packed, CHUNK).unwrap(), noise);
        // A zero header ends the unit; the rest is zeros.
        let mut ended = compress(&data[..CHUNK]);
        ended.extend_from_slice(&[0, 0]);
        ended.extend(compress(&data[CHUNK..2 * CHUNK]));
        let out = decompress(&ended, 2 * CHUNK).unwrap();
        assert_eq!(&out[..CHUNK], &data[..CHUNK]);
        assert!(out[CHUNK..].iter().all(|&byte| byte == 0));
        // Chunks past the unit are ignored.
        assert_eq!(decompress(&compress(&data), CHUNK).unwrap(), &data[..CHUNK]);
    }

    #[test]
    fn back_references_split_by_position() {
        assert_eq!(split(0x0000, 0), (1, 3));
        assert_eq!(split(0xF000 | 0x0FFF, 16), (16, 4098));
        // 17 bytes behind: 5 offset bits.
        assert_eq!(split(0xF800 | 0x07FF, 17), (32, 2050));
        // 2049 bytes and more: 12 offset bits, 4 length bits.
        assert_eq!(split(0xFFFF, 2049), (4096, 18));
        assert_eq!(split(0xFFFF, 4095), (4096, 18));
    }

    #[test]
    fn damaged_chunks_are_errors() {
        let data = text(CHUNK);
        let good = compress(&data);
        // A wrong signature.
        let mut bad = good.clone();
        bad[1] ^= 0x40;
        assert_eq!(decompress(&bad, CHUNK), Err(DAMAGED));
        // A chunk longer than the input.
        assert_eq!(decompress(&good[..good.len() - 1], CHUNK), Err(DAMAGED));
        // A back-reference before the start of the chunk.
        let mut input = (COMPRESSED | SIGNATURE | 2).to_le_bytes().to_vec();
        input.extend_from_slice(&[0b1, 0x00, 0x10]);
        assert_eq!(decompress(&input, CHUNK), Err(DAMAGED));
        // Output past the chunk's 4 KiB: a literal, then 4098 bytes.
        let mut input = (COMPRESSED | SIGNATURE | 4).to_le_bytes().to_vec();
        input.extend_from_slice(&[0b10, b'x', 0xFF, 0x0F]);
        assert_eq!(decompress(&input, CHUNK), Err(DAMAGED));
        // A stored chunk longer than the unit.
        let mut input = (SIGNATURE | 0x0FFF).to_le_bytes().to_vec();
        input.extend(vec![1; CHUNK]);
        assert_eq!(decompress(&input, 1024), Err(DAMAGED));
        // A token cut short.
        let mut input = (COMPRESSED | SIGNATURE | 2).to_le_bytes().to_vec();
        input.extend_from_slice(&[0b10, b'x', 0x00]);
        assert_eq!(decompress(&input, CHUNK), Err(DAMAGED));
    }

    proptest! {
        /// Random input never panics, and the output is always the unit.
        #[test]
        fn random_input_never_panics(
            input in prop::collection::vec(any::<u8>(), 0..10_000),
            units in 1_usize..5,
        ) {
            let mut out = vec![0; units * 2048];
            let _ = decompress_unit(&input, &mut out);
            prop_assert_eq!(out.len(), units * 2048);
        }

        /// Random chunks with valid headers (so the decoder gets past them)
        /// never panic either.
        #[test]
        fn random_chunks_never_panic(
            chunks in prop::collection::vec(
                (any::<bool>(), prop::collection::vec(any::<u8>(), 1..600)),
                1..6,
            ),
        ) {
            let mut input = Vec::new();
            for (compressed, data) in chunks {
                let flag = if compressed { COMPRESSED } else { 0 };
                let header = flag | SIGNATURE | (data.len() as u16 - 1);
                input.extend_from_slice(&header.to_le_bytes());
                input.extend(data);
            }
            let mut out = vec![0; 4 * CHUNK];
            let _ = decompress_unit(&input, &mut out);
            prop_assert_eq!(out.len(), 4 * CHUNK);
        }

        /// What the test compressor writes decompresses to what it read.
        #[test]
        fn compressed_data_round_trips(
            seed in prop::collection::vec(0_u8..4, 1..64),
            len in 1_usize..(4 * CHUNK),
        ) {
            let data: Vec<u8> = seed.iter().copied().cycle().take(len).collect();
            let out = decompress(&compress(&data), 4 * CHUNK).unwrap();
            prop_assert_eq!(&out[..len], data.as_slice());
        }
    }
}

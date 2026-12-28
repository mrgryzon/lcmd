//! LZ4 block decompression (the raw block format, no frame) with strict
//! bounds: every read of the input and every write and back reference of the
//! output is checked, and the output never grows past its limit.

/// The LZ4 data is damaged (or decompresses to more than its limit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lz4Error;

/// The shortest match.
const MIN_MATCH: usize = 4;

/// A length whose 4-bit field is `field`: 15 is followed by bytes to add, up
/// to and including the first that is not 255.
fn length(input: &[u8], at: &mut usize, field: u8) -> Result<usize, Lz4Error> {
    let mut length = usize::from(field);
    if field == 15 {
        loop {
            let byte = *input.get(*at).ok_or(Lz4Error)?;
            *at += 1;
            // At most 255 for each byte of the input.
            length = length.checked_add(usize::from(byte)).ok_or(Lz4Error)?;
            if byte != 255 {
                break;
            }
        }
    }
    Ok(length)
}

/// Decompresses the LZ4 block `input` to at most `limit` bytes.
pub fn decompress(input: &[u8], limit: usize) -> Result<Vec<u8>, Lz4Error> {
    let mut out: Vec<u8> = Vec::with_capacity(limit);
    let mut at = 0;
    loop {
        let token = *input.get(at).ok_or(Lz4Error)?;
        at += 1;
        let count = length(input, &mut at, token >> 4)?;
        let end = at.checked_add(count).ok_or(Lz4Error)?;
        let literals = input.get(at..end).ok_or(Lz4Error)?;
        if literals.len() > limit - out.len() {
            return Err(Lz4Error);
        }
        out.extend_from_slice(literals);
        at = end;
        // The last sequence has literals only.
        if at == input.len() {
            return Ok(out);
        }
        let offset = input.get(at..at + 2).ok_or(Lz4Error)?;
        let offset = usize::from(u16::from_le_bytes([offset[0], offset[1]]));
        at += 2;
        let count = length(input, &mut at, token & 15)?
            .checked_add(MIN_MATCH)
            .ok_or(Lz4Error)?;
        if offset == 0 || offset > out.len() || count > limit - out.len() {
            return Err(Lz4Error);
        }
        let from = out.len() - offset;
        if offset >= count {
            out.extend_from_within(from..from + count);
        } else {
            // The match overlaps what it writes (a repeated pattern).
            for index in from..from + count {
                let byte = out[index];
                out.push(byte);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn literals_and_matches_decode() {
        // 3 literals, a match of 9 at distance 3, then 5 literals.
        let input = [0x35, b'a', b'b', b'c', 3, 0, 0x50, 1, 2, 3, 4, 5];
        assert_eq!(
            decompress(&input, 17).unwrap(),
            b"abcabcabcabc\x01\x02\x03\x04\x05"
        );
        assert_eq!(decompress(&input, 16), Err(Lz4Error), "past the limit");
        // Long lengths: 15 + 255 + 2 literals.
        let mut long = vec![0xF0, 255, 2];
        long.extend([7; 272]);
        assert_eq!(decompress(&long, 4096).unwrap(), vec![7; 272]);
    }

    #[test]
    fn damaged_blocks_fail() {
        for input in [
            &[][..],
            &[0x10],
            &[0xF0],
            &[0xF0, 255],
            // No offset, half an offset, offset 0, before the start.
            &[0x10, b'a', 1],
            &[0x10, b'a', 0, 0, 0],
            &[0x10, b'a', 2, 0, 0],
            // A match right at the end: no last literals.
            &[0x10, b'a', 1, 0],
        ] {
            assert_eq!(decompress(input, 4096), Err(Lz4Error), "{input:?}");
        }
        // A bomb: a match of more than the limit.
        let mut bomb = vec![0x1F, b'a', 1, 0];
        bomb.extend([255; 4096]);
        bomb.extend([0, 0]);
        assert_eq!(decompress(&bomb, 8192), Err(Lz4Error));
    }

    proptest! {
        #[test]
        fn random_input_never_panics_or_exceeds_the_limit(
            input in proptest::collection::vec(any::<u8>(), 0..600),
            limit in 0_usize..4096,
        ) {
            if let Ok(out) = decompress(&input, limit) {
                prop_assert!(out.len() <= limit);
            }
        }
    }
}

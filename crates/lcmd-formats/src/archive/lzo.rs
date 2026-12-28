//! LZO1X decompression with strict bounds (every read of the input and every
//! write and back reference of the output checked), and Btrfs' segmented LZO
//! format around it: a 4-byte total length, then segments of a 4-byte length
//! and LZO1X data each, a segment header never crossing a sector boundary
//! (the rest of such a sector is padding).

/// Why LZO data cannot be decompressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LzoError {
    /// The input ends inside an instruction.
    InputOverrun,
    /// The output would exceed its bound.
    OutputOverrun,
    /// A back reference points before the start of the output.
    LookBehind,
    /// The stream is malformed (bad end marker, data after it, lengths).
    Malformed,
}

fn byte(input: &[u8], at: usize) -> Result<usize, LzoError> {
    input
        .get(at)
        .map(|&byte| usize::from(byte))
        .ok_or(LzoError::InputOverrun)
}

/// The length extension of a run of zero bytes at `*at`: 255 per zero byte
/// plus the first non-zero byte.
fn zero_run(input: &[u8], at: &mut usize) -> Result<usize, LzoError> {
    let start = *at;
    while byte(input, *at)? == 0 {
        *at += 1;
    }
    let value = byte(input, *at)?;
    *at += 1;
    (*at - 1 - start)
        .checked_mul(255)
        .and_then(|zeros| zeros.checked_add(value))
        .ok_or(LzoError::Malformed)
}

/// Copies `count` literal bytes from `input` at `*at` to `out`.
fn literals(
    input: &[u8],
    at: &mut usize,
    count: usize,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<(), LzoError> {
    let end = at.checked_add(count).ok_or(LzoError::InputOverrun)?;
    let bytes = input.get(*at..end).ok_or(LzoError::InputOverrun)?;
    if out.len() + count > limit {
        return Err(LzoError::OutputOverrun);
    }
    out.extend_from_slice(bytes);
    *at = end;
    Ok(())
}

/// Decompresses the LZO1X stream `input`, appending to `out` at most up to
/// `limit` bytes in all. Back references reach only the bytes this stream
/// produced.
pub fn decompress(input: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<(), LzoError> {
    let base = out.len();
    if input.len() < 3 {
        return Err(LzoError::InputOverrun);
    }
    let mut at = 0;
    // A bitstream version (LZO-RLE of the Linux kernel): only version 0 is
    // plain LZO1X.
    if input.len() >= 5 && input[0] == 17 {
        if input[1] != 0 {
            return Err(LzoError::Malformed);
        }
        at = 2;
    }
    // The state: 0 at the start or after a match without trailing literals,
    // 1 to 3 after that many trailing literals, 4 after a literal run.
    let mut state;
    let first = byte(input, at)?;
    if first > 17 {
        at += 1;
        let count = first - 17;
        literals(input, &mut at, count, out, limit)?;
        state = if count < 4 { count } else { 4 };
    } else {
        state = 0;
    }
    loop {
        let instruction = byte(input, at)?;
        at += 1;
        let (distance, length, next);
        if instruction < 16 {
            if state == 0 {
                // A literal run.
                let mut count = instruction;
                if count == 0 {
                    count = zero_run(input, &mut at)?
                        .checked_add(15)
                        .ok_or(LzoError::Malformed)?;
                }
                literals(input, &mut at, count + 3, out, limit)?;
                state = 4;
                continue;
            }
            next = instruction & 3;
            let low = byte(input, at)?;
            at += 1;
            if state == 4 {
                distance = 1 + 0x800 + (instruction >> 2) + (low << 2);
                length = 3;
            } else {
                distance = 1 + (instruction >> 2) + (low << 2);
                length = 2;
            }
        } else if instruction >= 64 {
            next = instruction & 3;
            distance = 1 + ((instruction >> 2) & 7) + (byte(input, at)? << 3);
            at += 1;
            length = (instruction >> 5) + 1;
        } else if instruction >= 32 {
            let mut count = (instruction & 31) + 2;
            if count == 2 {
                count = zero_run(input, &mut at)?
                    .checked_add(33)
                    .ok_or(LzoError::Malformed)?;
            }
            let value = byte(input, at)? | (byte(input, at + 1)? << 8);
            at += 2;
            distance = 1 + (value >> 2);
            next = value & 3;
            length = count;
        } else {
            let mut count = (instruction & 7) + 2;
            if count == 2 {
                count = zero_run(input, &mut at)?
                    .checked_add(9)
                    .ok_or(LzoError::Malformed)?;
            }
            let value = byte(input, at)? | (byte(input, at + 1)? << 8);
            at += 2;
            let far = ((instruction & 8) << 11) + (value >> 2);
            if far == 0 {
                // The end marker: 0x11 0x00 0x00, the last bytes of the input.
                if count != 3 || at != input.len() {
                    return Err(LzoError::Malformed);
                }
                return Ok(());
            }
            distance = far + 0x4000;
            next = value & 3;
            length = count;
        }
        let produced = out.len() - base;
        if distance > produced {
            return Err(LzoError::LookBehind);
        }
        if out.len() + length > limit {
            return Err(LzoError::OutputOverrun);
        }
        let from = out.len() - distance;
        for index in 0..length {
            let value = out[from + index];
            out.push(value);
        }
        literals(input, &mut at, next, out, limit)?;
        state = next;
    }
}

fn le32(input: &[u8], at: usize) -> Option<usize> {
    let bytes = input.get(at..at.checked_add(4)?)?;
    usize::try_from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])).ok()
}

/// Decompresses a Btrfs LZO extent `input` (sectors of `sectorsize` bytes) to
/// at most `limit` bytes.
pub fn decompress_btrfs(
    input: &[u8],
    sectorsize: usize,
    limit: usize,
) -> Result<Vec<u8>, LzoError> {
    let total = le32(input, 0).ok_or(LzoError::InputOverrun)?;
    if sectorsize == 0 || total < 4 || total > input.len() {
        return Err(LzoError::Malformed);
    }
    let input = &input[..total];
    let mut out = Vec::with_capacity(limit.min(1 << 17));
    let mut at = 4;
    while at < total && out.len() < limit {
        let segment = le32(input, at).ok_or(LzoError::InputOverrun)?;
        at += 4;
        let end = at.checked_add(segment).ok_or(LzoError::Malformed)?;
        let data = input.get(at..end).ok_or(LzoError::InputOverrun)?;
        decompress(data, &mut out, limit)?;
        at = end;
        let left = sectorsize - at % sectorsize;
        if left < 4 {
            at += left;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &[u8], limit: usize) -> Result<Vec<u8>, LzoError> {
        let mut out = Vec::new();
        decompress(input, &mut out, limit).map(|()| out)
    }

    #[test]
    fn literal_runs_and_matches_decode() {
        // "hello" as a first literal run, then the end marker.
        assert_eq!(
            run(&[17 + 5, b'h', b'e', b'l', b'l', b'o', 0x11, 0, 0], 100).unwrap(),
            b"hello"
        );
        // "abcd" then an M2 match (instruction 64..255) of 4 bytes at distance
        // 4: length - 1 in the top 3 bits, the low 3 bits of distance - 1
        // above the 2 bits of trailing literals, the rest in the next byte.
        let m2 = (3 << 5) | (3 << 2);
        assert_eq!(
            run(&[17 + 4, b'a', b'b', b'c', b'd', m2, 0, 0x11, 0, 0], 100).unwrap(),
            b"abcdabcd"
        );
        // An M3 match (instruction 32..63) of 10 bytes at distance 1 after "z",
        // with 2 trailing literals.
        let m3 = 32 | (10 - 2);
        assert_eq!(
            run(&[17 + 1, b'z', m3, 2, 0, b'x', b'y', 0x11, 0, 0], 100).unwrap(),
            b"zzzzzzzzzzzxy"
        );
        // A long literal run (zero-run length extension) after an empty start.
        let mut input = vec![0, 0, 10];
        input.extend(std::iter::repeat_n(b'q', 255 + 10 + 18));
        input.extend([0x11, 0, 0]);
        assert_eq!(run(&input, 1000).unwrap(), vec![b'q'; 283]);
        // The empty stream.
        assert_eq!(run(&[0x11, 0, 0], 10).unwrap(), b"");
    }

    #[test]
    fn bad_streams_fail_without_panicking() {
        // Truncated, references before the start, output bound, end marker
        // followed by data, wrong end marker length.
        assert_eq!(run(&[17 + 5, b'h', b'e'], 100), Err(LzoError::InputOverrun));
        assert_eq!(
            run(&[17 + 1, b'a', 3 << 5 | 7 << 2, 9, 0x11, 0, 0], 100),
            Err(LzoError::LookBehind)
        );
        assert_eq!(
            run(&[17 + 5, b'h', b'e', b'l', b'l', b'o', 0x11, 0, 0], 4),
            Err(LzoError::OutputOverrun)
        );
        assert_eq!(
            run(&[17 + 1, b'a', 0x11, 0, 0, 1], 100),
            Err(LzoError::Malformed)
        );
        assert_eq!(
            run(&[17 + 1, b'a', 0x12, 0, 0], 100),
            Err(LzoError::Malformed)
        );
        assert_eq!(run(&[0, 0, 0, 0], 100), Err(LzoError::InputOverrun));
        assert_eq!(run(&[17, 1, 0, 0, 0], 100), Err(LzoError::Malformed));
    }

    #[test]
    fn btrfs_segments_skip_sector_padding() {
        let segment = [17 + 3, b'a', b'b', b'c', 0x11, 0, 0];
        // Two segments in 16-byte "sectors": 4 + 4 + 7 = 15 leaves 1 byte, the
        // second segment header starts at 16.
        let mut input = vec![0; 4];
        input.extend(u32::try_from(segment.len()).unwrap().to_le_bytes());
        input.extend(segment);
        input.push(0);
        input.extend(u32::try_from(segment.len()).unwrap().to_le_bytes());
        input.extend(segment);
        let total = u32::try_from(input.len()).unwrap();
        input[..4].copy_from_slice(&total.to_le_bytes());
        assert_eq!(decompress_btrfs(&input, 16, 100).unwrap(), b"abcabc");
        // Decoding stops once the output is complete.
        assert_eq!(decompress_btrfs(&input, 16, 3).unwrap(), b"abc");
        assert_eq!(
            decompress_btrfs(&input, 16, 2).unwrap_err(),
            LzoError::OutputOverrun
        );
        input[..4].copy_from_slice(&1000_u32.to_le_bytes());
        assert_eq!(
            decompress_btrfs(&input, 16, 100).unwrap_err(),
            LzoError::Malformed
        );
    }
}

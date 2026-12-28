//! Plain LZ77 decompression ([MS-XCA] 2.3, 2.4), as the data deduplication
//! of Windows Server stores the chunks it compresses ([`super::dedup`]).
//!
//! The input is a 32-bit little-endian flag word, then the 32 items it
//! describes (most significant bit first; 0: a literal byte, 1: a match),
//! then the next flag word. A match is a 16-bit word: its top 13 bits are the
//! offset minus 1, its low 3 bits the length minus 3; 7 there means more:
//! a half byte (two matches share a byte, the low half first), and 15 there a
//! byte, and 255 there the whole length minus 3 in a 16-bit word (0 there:
//! in a 32-bit word).
//!
//! The input is hostile: the output never grows past its buffer, every match
//! is checked against the bytes produced, an input that ends early is an
//! error, and nothing panics. The time is linear in the output; bytes left
//! over after the output is full (the end marker Windows writes) are ignored.

const DAMAGED: &str = crate::n_!("a chunk of a deduplicated NTFS file is damaged");

/// The input, read a piece at a time.
struct Input<'a> {
    data: &'a [u8],
    at: usize,
}

impl Input<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], &'static str> {
        let bytes = self
            .data
            .get(self.at..self.at.saturating_add(N))
            .ok_or(DAMAGED)?;
        self.at += N;
        let mut out = [0; N];
        out.copy_from_slice(bytes);
        Ok(out)
    }

    fn byte(&mut self) -> Result<usize, &'static str> {
        Ok(usize::from(self.take::<1>()?[0]))
    }
}

/// Decompresses `input` into `out`, which it fills exactly.
pub(crate) fn decompress(input: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    let mut input = Input { data: input, at: 0 };
    let mut produced = 0;
    let mut flags = 0_u32;
    let mut flag_count = 0;
    // Where the half byte of the match before lies, its high half unused.
    let mut half: Option<usize> = None;
    while produced < out.len() {
        if flag_count == 0 {
            flags = u32::from_le_bytes(input.take()?);
            flag_count = 32;
        }
        flag_count -= 1;
        if flags & (1 << flag_count) == 0 {
            out[produced] = input.take::<1>()?[0];
            produced += 1;
            continue;
        }
        let word = usize::from(u16::from_le_bytes(input.take()?));
        let offset = (word >> 3) + 1;
        let mut length = word & 7;
        if length == 7 {
            length = if let Some(at) = half.take() {
                usize::from(input.data[at] >> 4)
            } else {
                half = Some(input.at);
                input.byte()? & 0xF
            };
            if length == 15 {
                length = input.byte()?;
                if length == 255 {
                    length = usize::from(u16::from_le_bytes(input.take()?));
                    if length == 0 {
                        length = usize::try_from(u32::from_le_bytes(input.take()?))
                            .map_err(|_| DAMAGED)?;
                    }
                    length = length.checked_sub(15 + 7).ok_or(DAMAGED)?;
                }
                length += 15;
            }
            length += 7;
        }
        length += 3;
        if offset > produced || length > out.len() - produced {
            return Err(DAMAGED);
        }
        // Byte by byte: a match may overlap the bytes it makes.
        for at in produced..produced + length {
            out[at] = out[at - offset];
        }
        produced += length;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)]
pub(crate) mod tests {
    use super::super::test_codec::{Token, matches};
    use super::*;

    /// A plain LZ77 compressor for the tests (greedy matches; the flag word
    /// of the last items filled with ones, as Windows ends its output).
    pub(crate) fn compress(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 4];
        let mut flags_at = 0;
        let mut flags = 0_u32;
        let mut count = 0;
        let mut half: Option<usize> = None;
        let mut flag = |out: &mut Vec<u8>, bit: u32, flags_at: &mut usize| {
            flags = (flags << 1) | bit;
            count += 1;
            if count == 32 {
                out[*flags_at..*flags_at + 4].copy_from_slice(&flags.to_le_bytes());
                *flags_at = out.len();
                out.extend_from_slice(&[0; 4]);
                count = 0;
                flags = 0;
            }
        };
        for token in matches(data, 3, 0xFFFF + 3, 8192) {
            match token {
                Token::Literal(byte) => {
                    out.push(byte);
                    flag(&mut out, 0, &mut flags_at);
                }
                Token::Match(length, offset) => {
                    let extra = length - 3;
                    let word = ((offset - 1) << 3) | extra.min(7);
                    out.extend_from_slice(&(word as u16).to_le_bytes());
                    if extra >= 7 {
                        let nibble = (extra - 7).min(15);
                        if let Some(at) = half.take() {
                            out[at] |= (nibble as u8) << 4;
                        } else {
                            half = Some(out.len());
                            out.push(nibble as u8);
                        }
                        if extra - 7 >= 15 {
                            let rest = extra - 7 - 15;
                            if rest < 255 {
                                out.push(rest as u8);
                            } else {
                                out.push(255);
                                out.extend_from_slice(&(extra as u16).to_le_bytes());
                            }
                        }
                    }
                    flag(&mut out, 1, &mut flags_at);
                }
            }
        }
        // The rest of the last flag word: ones.
        let left = 32 - count;
        let last = if left == 32 {
            u32::MAX
        } else {
            (flags << left) | ((1 << left) - 1)
        };
        out[flags_at..flags_at + 4].copy_from_slice(&last.to_le_bytes());
        out
    }

    fn decompressed(input: &[u8], len: usize) -> Result<Vec<u8>, &'static str> {
        let mut out = vec![0xAA; len];
        decompress(input, &mut out)?;
        Ok(out)
    }

    /// The first bytes of a chunk Windows Server 2025 compressed (a text
    /// file of numbered lines): 29 literals, a match whose length is in a
    /// half byte, a literal, a match whose length is in the other half and
    /// a byte.
    #[test]
    fn windows_chunks_decompress() {
        let mut input = 5_u32.to_le_bytes().to_vec();
        input.extend_from_slice(b"dedup line 1 with some text\r\n");
        input.extend_from_slice(&[0xE7, 0x00, 0xF1, 0x32, 0xE7, 0x00, 0x03]);
        let expected = b"dedup line 1 with some text\r\ndedup line 2 with some text\r\ndedup line ";
        assert_eq!(decompressed(&input, expected.len()).unwrap(), expected);
    }

    #[test]
    fn data_round_trips() {
        let text: Vec<u8> = (0..)
            .flat_map(|n: u32| format!("line {n:05} of some text\n").into_bytes())
            .take(131_072)
            .collect();
        for len in [0, 1, 2, 3, 31, 32, 33, 100, 4096, 65_536, 131_072] {
            let data = &text[..len];
            assert_eq!(decompressed(&compress(data), len).unwrap(), data, "{len}");
        }
        // Long runs: lengths in a half byte, a byte, two and four bytes.
        for len in [10, 24, 25, 3 + 7 + 15 + 254, 3 + 7 + 15 + 255, 5000, 70_000] {
            let mut data = vec![b'x'];
            data.extend(std::iter::repeat_n(b'y', len));
            let packed = compress(&data);
            assert_eq!(decompressed(&packed, data.len()).unwrap(), data, "{len}");
        }
        // A 32-bit length.
        let mut input = 0x4000_0000_u32.to_le_bytes().to_vec();
        input.push(b'z');
        input.extend_from_slice(&[0x07, 0x00, 0x0F, 0xFF, 0, 0]);
        input.extend_from_slice(&99_997_u32.to_le_bytes());
        assert_eq!(decompressed(&input, 100_001).unwrap(), vec![b'z'; 100_001]);
    }

    #[test]
    fn damage_is_an_error() {
        let data: Vec<u8> = (0..5000_u32)
            .flat_map(|n| (n % 251).to_le_bytes())
            .collect();
        let packed = compress(&data);
        // Cut short.
        for cut in [0, 3, 4, 10, packed.len() / 2] {
            assert!(decompressed(&packed[..cut], data.len()).is_err(), "{cut}");
        }
        // A match before the start.
        let mut input = 0x8000_0000_u32.to_le_bytes().to_vec();
        input.extend_from_slice(&[0x00, 0x00]);
        assert_eq!(decompressed(&input, 3), Err(DAMAGED));
        // A match past the end of the output.
        let mut input = 0x4000_0000_u32.to_le_bytes().to_vec();
        input.extend_from_slice(&[b'a', 0x01, 0x00]);
        assert_eq!(decompressed(&input, 3), Err(DAMAGED));
        // A long length below its minimum.
        let mut input = 0x4000_0000_u32.to_le_bytes().to_vec();
        input.extend_from_slice(&[b'a', 0x07, 0x00, 0x0F, 0xFF, 0x05, 0x00]);
        assert_eq!(decompressed(&input, 100), Err(DAMAGED));
    }

    proptest::proptest! {
        #[test]
        fn random_input_never_panics(
            input in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..2000),
            len in 0_usize..70_000,
        ) {
            let _ = decompressed(&input, len);
        }

        #[test]
        fn random_data_round_trips(
            data in proptest::collection::vec(0_u8..4, 0..5000),
        ) {
            proptest::prop_assert_eq!(decompressed(&compress(&data), data.len()).unwrap(), data);
        }
    }
}

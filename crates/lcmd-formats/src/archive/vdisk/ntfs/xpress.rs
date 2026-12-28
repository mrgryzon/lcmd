//! XPRESS Huffman decompression ([MS-XCA] 2.1, 2.2), as Windows' WOF stores
//! the chunks of files compressed with XPRESS4K, XPRESS8K or XPRESS16K.
//!
//! A chunk starts with 256 bytes of 4-bit code lengths for 512 symbols (the
//! low nibble first), then a bit stream of 16-bit little-endian words read
//! most significant bit first, two words ahead of the bytes read between
//! them. Symbols below 256 are literals; the others are matches: the low 4
//! bits are the length minus 3 (15: more in the next byte, and 255 there: the
//! length minus 3 in the next two bytes), the high 4 the number of bits of the
//! offset below its top bit, which follow in the bit stream. A block holds at
//! most 64 KiB (one Huffman table); WOF chunks are at most 16 KiB.
//!
//! The input is hostile: the output never grows past the chunk, every match
//! is checked against the bytes produced, a stream that ends early reads
//! zeros for its last words (the bytes of long lengths must be there), and
//! nothing panics. The time is linear in the output.
use super::huffman::Decoder;

/// The largest chunk one Huffman table covers.
pub(crate) const MAX_CHUNK: usize = 1 << 16;
/// Symbols, and the bytes of their code lengths.
const SYMBOLS: usize = 512;
const TABLE: usize = SYMBOLS / 2;
/// Longest code.
const MAX_LEN: u32 = 15;

const DAMAGED: &str = crate::n_!("an NTFS file compressed by Windows is damaged");

/// The input after the table: the bit buffer of [MS-XCA] 2.2.4.
struct Input<'a> {
    data: &'a [u8],
    /// The next byte or word to read.
    at: usize,
    /// The next bits, the first one highest.
    bits: u32,
    /// Bits in `bits` past the first 16.
    extra: u32,
}

impl Input<'_> {
    /// The 16-bit word at the read position (zero past the end) and what
    /// follows it.
    fn word(&mut self) -> u32 {
        let word = self.data.get(self.at..self.at + 2).map_or(0, |bytes| {
            u32::from(u16::from_le_bytes([bytes[0], bytes[1]]))
        });
        self.at = self.at.saturating_add(2);
        word
    }

    fn byte(&mut self) -> Result<u32, &'static str> {
        let byte = *self.data.get(self.at).ok_or(DAMAGED)?;
        self.at += 1;
        Ok(u32::from(byte))
    }

    /// Drops the next `count` bits (at most 16) and reads a word when fewer
    /// than 16 are left.
    fn consume(&mut self, count: u32) {
        self.bits = self.bits.checked_shl(count).unwrap_or(0);
        if count <= self.extra {
            self.extra -= count;
        } else {
            // 1 to 16 bits short of 16.
            let missing = count - self.extra;
            let word = self.word();
            self.bits |= word << missing;
            self.extra = 16 - missing;
        }
    }
}

/// Decompresses the chunk `input` into `out` (as long as the chunk, at most
/// [`MAX_CHUNK`]), which it fills exactly.
pub(crate) fn decompress(input: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    if out.len() > MAX_CHUNK {
        return Err(DAMAGED);
    }
    decompress_blocks(input, out)
}

/// Decompresses `input` into `out` (any length; the caller bounds it), which
/// it fills exactly: one block of at most 64 KiB of output after another
/// ([MS-XCA] 2.2.4), each with its own table of code lengths, which starts
/// where the bit stream of the block before it ends (after the two words
/// read ahead). Matches may reach back into earlier blocks.
pub(crate) fn decompress_blocks(input: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    let mut at = 0;
    let mut produced = 0;
    while produced < out.len() {
        let end = produced.saturating_add(MAX_CHUNK).min(out.len());
        at = block(input, at, out, &mut produced, end)?;
    }
    Ok(())
}

/// Decodes the block whose table starts at `at` of `input` into `out` from
/// `produced` until at least `end`, and returns where its input ends.
fn block(
    input: &[u8],
    at: usize,
    out: &mut [u8],
    produced: &mut usize,
    end: usize,
) -> Result<usize, &'static str> {
    let table = input
        .get(at..at.checked_add(TABLE).ok_or(DAMAGED)?)
        .ok_or(DAMAGED)?;
    let mut lengths = [0_u8; SYMBOLS];
    for (index, &byte) in table.iter().enumerate() {
        lengths[2 * index] = byte & 0x0F;
        lengths[2 * index + 1] = byte >> 4;
    }
    let decoder = Decoder::new(&lengths, MAX_LEN)?;
    let mut input = Input {
        data: input,
        at: at + TABLE,
        bits: 0,
        extra: 16,
    };
    input.bits = input.word() << 16;
    input.bits |= input.word();
    while *produced < end {
        let (symbol, length) = decoder.decode(input.bits >> (32 - MAX_LEN))?;
        input.consume(length);
        if let Ok(literal) = u8::try_from(symbol) {
            out[*produced] = literal;
            *produced += 1;
            continue;
        }
        let symbol = u32::from(symbol) - 256;
        let mut length = symbol & 15;
        let offset_bits = symbol >> 4;
        if length == 15 {
            length += input.byte()?;
            if length == 15 + 255 {
                length = input.byte()? | input.byte()? << 8;
            }
        }
        let length = length as usize + 3;
        let offset = if offset_bits == 0 {
            1
        } else {
            (input.bits >> (32 - offset_bits)) + (1 << offset_bits)
        };
        input.consume(offset_bits);
        let offset = offset as usize;
        if offset > *produced || length > out.len() - *produced {
            return Err(DAMAGED);
        }
        // Byte by byte: the source may overlap what is being written.
        for index in *produced..*produced + length {
            out[index] = out[index - offset];
        }
        *produced += length;
    }
    // Past the end of the input when its last words were missing (they
    // read as zeros): a block after it finds no table.
    Ok(input.at)
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::super::test_codec::{Token, canonical, lengths_for, matches};
    use super::*;

    /// The bit stream of [`compress`]: words written two ahead of the bytes,
    /// as the decoder reads them.
    struct Output {
        out: Vec<u8>,
        next: usize,
        after: usize,
        bits: u64,
        count: u32,
    }

    impl Output {
        fn put(&mut self, value: u32, count: u32) {
            self.bits = self.bits << count | u64::from(value);
            self.count += count;
            if self.count > 16 {
                self.count -= 16;
                let word = (self.bits >> self.count) as u16;
                self.out[self.next..self.next + 2].copy_from_slice(&word.to_le_bytes());
                self.next = self.after;
                self.after = self.out.len();
                self.out.extend_from_slice(&[0, 0]);
                self.bits &= (1 << self.count) - 1;
            }
        }
    }

    /// A simple XPRESS Huffman compressor for the tests (the fixtures come
    /// from `wof_make.py`, checked with 7-Zip): greedy matches, the
    /// end-of-data symbol Windows writes.
    pub(crate) fn compress(data: &[u8]) -> Vec<u8> {
        block(data, true)
    }

    /// Data of any length in blocks of 64 KiB, each compressed on its own,
    /// the end-of-data symbol in the last one only.
    pub(crate) fn compress_blocks(data: &[u8]) -> Vec<u8> {
        let blocks: Vec<&[u8]> = data.chunks(MAX_CHUNK).collect();
        let mut out = Vec::new();
        for (index, piece) in blocks.iter().enumerate() {
            out.extend(block(piece, index + 1 == blocks.len()));
        }
        out
    }

    /// One block (at most 64 KiB), with the end-of-data symbol when `last`.
    fn block(data: &[u8], last: bool) -> Vec<u8> {
        let tokens = matches(data, 3, data.len(), 65535);
        let mut freqs = vec![0_u32; SYMBOLS];
        let symbol = |length: usize, offset: usize| {
            let bits = usize::BITS - 1 - offset.leading_zeros();
            256 + (bits as usize) * 16 + (length - 3).min(15)
        };
        for token in &tokens {
            match *token {
                Token::Literal(byte) => freqs[usize::from(byte)] += 1,
                Token::Match(length, offset) => freqs[symbol(length, offset)] += 1,
            }
        }
        freqs[256] += 1;
        let lengths = lengths_for(&freqs, MAX_LEN);
        let codes = canonical(&lengths);
        let mut out: Vec<u8> = (0..TABLE)
            .map(|index| lengths[2 * index] | lengths[2 * index + 1] << 4)
            .collect();
        out.extend_from_slice(&[0; 4]);
        let mut output = Output {
            out,
            next: TABLE,
            after: TABLE + 2,
            bits: 0,
            count: 0,
        };
        let code = |output: &mut Output, symbol: usize| {
            output.put(codes[symbol], u32::from(lengths[symbol]));
        };
        for token in &tokens {
            match *token {
                Token::Literal(byte) => code(&mut output, usize::from(byte)),
                Token::Match(length, offset) => {
                    code(&mut output, symbol(length, offset));
                    if length - 3 >= 15 {
                        if length - 3 - 15 < 255 {
                            output.out.push((length - 3 - 15) as u8);
                        } else {
                            output.out.push(255);
                            output
                                .out
                                .extend_from_slice(&((length - 3) as u16).to_le_bytes());
                        }
                    }
                    let bits = usize::BITS - 1 - offset.leading_zeros();
                    output.put((offset - (1 << bits)) as u32, bits);
                }
            }
        }
        if last {
            code(&mut output, 256);
        }
        let word = ((output.bits << (16 - output.count)) as u16).to_le_bytes();
        let next = output.next;
        output.out[next..next + 2].copy_from_slice(&word);
        output.out
    }

    fn decompressed(input: &[u8], len: usize) -> Result<Vec<u8>, &'static str> {
        let mut out = vec![0xAA; len];
        decompress(input, &mut out)?;
        Ok(out)
    }

    pub(crate) fn text(len: usize) -> Vec<u8> {
        (0..)
            .flat_map(|n: u32| format!("line {n:05} of some text\n").into_bytes())
            .take(len)
            .collect()
    }

    #[test]
    fn chunks_round_trip() {
        for len in [1, 2, 3, 100, 4096, 8192, 16384, MAX_CHUNK] {
            let data = text(len);
            let packed = compress(&data);
            assert_eq!(decompressed(&packed, len).unwrap(), data, "{len}");
        }
        // Long runs: lengths in one, then in two extra bytes.
        for len in [3 + 15 + 254, 3 + 15 + 255, 5000] {
            let mut data = vec![b'x'];
            data.extend(std::iter::repeat_n(b'y', len));
            let packed = compress(&data);
            assert!(packed.len() < 300, "{len}");
            assert_eq!(decompressed(&packed, data.len()).unwrap(), data);
        }
    }

    /// Data longer than one table covers: one block after another, matches
    /// into the block before.
    #[test]
    fn blocks_round_trip() {
        for len in [MAX_CHUNK + 1, 100_000, 2 * MAX_CHUNK, 128 * 1024 + 3] {
            let data = text(len);
            let packed = compress_blocks(&data);
            let mut out = vec![0; len];
            decompress_blocks(&packed, &mut out).unwrap();
            assert_eq!(out, data, "{len}");
            // `decompress` covers one table only.
            assert_eq!(decompress(&packed, &mut out), Err(DAMAGED));
        }
        // A second block that refers to the first: "ab" repeated across the
        // boundary, the second block one match of offset 2.
        let data: Vec<u8> = b"ab".iter().copied().cycle().take(MAX_CHUNK + 6).collect();
        let mut packed = compress_blocks(&data[..MAX_CHUNK]);
        let mut lengths = [0_u8; SYMBOLS];
        // 256 + (1 << 4) + 3: one offset bit, length 6.
        lengths[256 + 16 + 3] = 1;
        lengths[b'a' as usize] = 1;
        packed.extend((0..TABLE).map(|index| lengths[2 * index] | lengths[2 * index + 1] << 4));
        // The match (code 1), then its offset bit (0: offset 2).
        packed.extend_from_slice(&[0x00, 0x80, 0, 0]);
        let mut out = vec![0; data.len()];
        decompress_blocks(&packed, &mut out).unwrap();
        assert_eq!(out, data);
        // A second block without its table.
        let packed = compress_blocks(&data[..MAX_CHUNK]);
        assert_eq!(decompress_blocks(&packed, &mut out), Err(DAMAGED));
    }

    /// A chunk built by hand: "abcabcabcabc" then 4 newlines.
    #[test]
    fn hand_built_chunk_decodes() {
        // Lengths 2, 2, 3, 3, 3, 3: '\n' 00, 256 (offset 1, length 3) 01,
        // 'a' 100, 'b' 101, 'c' 110, 278 (one offset bit, length 9) 111.
        let mut lengths = [0_u8; SYMBOLS];
        for &symbol in b"abc" {
            lengths[usize::from(symbol)] = 3;
        }
        lengths[usize::from(b'\n')] = 2;
        lengths[256] = 2;
        lengths[278] = 3;
        let mut input: Vec<u8> = (0..TABLE)
            .map(|index| lengths[2 * index] | lengths[2 * index + 1] << 4)
            .collect();
        // a b c, 278 with offset bit 1 (offset 2 + 1), '\n', 256.
        let bits: u32 = 0b1_0010_1110_1111_0001 << (32 - 17);
        input.extend_from_slice(&((bits >> 16) as u16).to_le_bytes());
        input.extend_from_slice(&(bits as u16).to_le_bytes());
        input.extend_from_slice(&[0; 4]);
        assert_eq!(decompressed(&input, 16).unwrap(), b"abcabcabcabc\n\n\n\n");
        // Three codes of 2 bits and four of 3 do not fit: refused.
        lengths[usize::from(b'd')] = 2;
        let mut input: Vec<u8> = (0..TABLE)
            .map(|index| lengths[2 * index] | lengths[2 * index + 1] << 4)
            .collect();
        input.extend_from_slice(&[0; 8]);
        assert_eq!(decompressed(&input, 16), Err(DAMAGED));
    }

    #[test]
    fn damaged_chunks_are_errors() {
        let data = text(4096);
        let good = compress(&data);
        // No table.
        assert_eq!(decompressed(&good[..100], 4096), Err(DAMAGED));
        // A table that claims too many codes.
        let mut bad = good.clone();
        bad[..TABLE].fill(0x11);
        assert_eq!(decompressed(&bad, 4096), Err(DAMAGED));
        // Cut short: the missing words read as zeros, which decode to
        // something wrong or fail; never past the chunk.
        if let Ok(out) = decompressed(&good[..good.len() / 2], 4096) {
            assert_ne!(out, data);
        }
        // A match before the start: the first symbol is a match.
        let mut lengths = [0_u8; SYMBOLS];
        lengths[256] = 1;
        lengths[usize::from(b'a')] = 1;
        let mut input: Vec<u8> = (0..TABLE)
            .map(|index| lengths[2 * index] | lengths[2 * index + 1] << 4)
            .collect();
        input.extend_from_slice(&[0xFF, 0xFF, 0, 0]);
        assert_eq!(decompressed(&input, 16), Err(DAMAGED));
        // A match past the end of the chunk: 'a', then offset 1 length 3
        // into 2 bytes.
        let mut input: Vec<u8> = (0..TABLE)
            .map(|index| lengths[2 * index] | lengths[2 * index + 1] << 4)
            .collect();
        // 'a' (code 0), 256 (code 1).
        input.extend_from_slice(&[0x00, 0x40, 0, 0]);
        assert_eq!(decompressed(&input, 2), Err(DAMAGED));
        assert_eq!(decompressed(&input, 4).unwrap(), b"aaaa");
        // The bytes of a long length missing.
        lengths[256 + 15] = 1;
        lengths[256] = 0;
        let mut input: Vec<u8> = (0..TABLE)
            .map(|index| lengths[2 * index] | lengths[2 * index + 1] << 4)
            .collect();
        input.extend_from_slice(&[0x00, 0x40, 0, 0]);
        assert_eq!(decompressed(&input, 100), Err(DAMAGED));
        // Chunks larger than one table covers are refused.
        assert_eq!(decompressed(&good, MAX_CHUNK + 1), Err(DAMAGED));
    }

    proptest! {
        /// Random input never panics, and the output stays the chunk.
        #[test]
        fn random_input_never_panics(
            input in prop::collection::vec(any::<u8>(), 0..6000),
            len in 0_usize..20_000,
        ) {
            let mut out = vec![0; len];
            let _ = decompress(&input, &mut out);
            prop_assert_eq!(out.len(), len);
        }

        /// Random bytes after a valid first block never panic, and the
        /// output stays as long as asked.
        #[test]
        fn random_later_blocks_never_panic(
            tail in prop::collection::vec(any::<u8>(), 0..2000),
            extra in 1_usize..70_000,
        ) {
            let mut input = compress_blocks(&text(MAX_CHUNK));
            input.extend(tail);
            let mut out = vec![0; MAX_CHUNK + extra];
            let _ = decompress_blocks(&input, &mut out);
            prop_assert_eq!(out.len(), MAX_CHUNK + extra);
        }

        /// A valid table (so decoding gets past it) over random bits never
        /// panics either.
        #[test]
        fn random_bits_never_panic(
            seed in prop::collection::vec(0_u8..8, 1..64),
            bits in prop::collection::vec(any::<u8>(), 0..4000),
        ) {
            let data: Vec<u8> = seed.iter().copied().cycle().take(4096).collect();
            let mut input = compress(&data)[..TABLE].to_vec();
            input.extend(bits);
            let mut out = vec![0; 4096];
            let _ = decompress(&input, &mut out);
        }

        /// What the test compressor writes decompresses to what it read.
        #[test]
        fn compressed_data_round_trips(
            seed in prop::collection::vec(any::<u8>(), 1..64),
            repeat in 1_usize..8,
            len in 1_usize..16_384,
        ) {
            let data: Vec<u8> = seed
                .iter()
                .flat_map(|&byte| std::iter::repeat_n(byte, repeat))
                .cycle()
                .take(len)
                .collect();
            prop_assert_eq!(decompressed(&compress(&data), len).unwrap(), data);
        }
    }
}

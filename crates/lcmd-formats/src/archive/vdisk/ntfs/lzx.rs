//! LZX decompression as WIM files and Windows' WOF use it (`compact
//! /exe:lzx`): chunks of at most 32 KiB, each decompressed on its own (the
//! format of Microsoft's LZX without the E8 header bit; reference: wimlib's
//! documentation of the format).
//!
//! A chunk is a series of blocks in a bit stream of 16-bit little-endian
//! words read most significant bit first. Each block starts with its type
//! (3 bits) and size (one bit set for 32 KiB, else 16 bits):
//!
//! - verbatim (1) and aligned offset (2) blocks carry Huffman codes, coded
//!   as changes to the code lengths of the block before with a 20-symbol
//!   pretree (aligned blocks first carry an 8-symbol code for the low 3 bits
//!   of long offsets): the main code (256 literals and 240 match headers:
//!   30 offset slots by 8 length headers), and the length code (249 longer
//!   lengths). Offset slots 0 to 2 repeat one of the last three offsets;
//!   the others carry footer bits after their base.
//! - uncompressed (3) blocks align the stream to 16 bits (1 to 16 bits
//!   skipped), carry the three recent offsets (32 bits each) and then the
//!   bytes as they are (one padding byte after an odd count).
//!
//! After the blocks, the 32-bit operands after 0xE8 bytes (x86 calls) are
//! turned back from absolute to relative, with the file size 12000000 as
//! WIM uses it.
//!
//! The input is hostile: the output never grows past the chunk, every block
//! size and match is checked against it, the code lengths are checked by
//! [`Decoder`], a stream that ends early reads zeros for its last words (the
//! bytes of uncompressed blocks must be there), and nothing panics. The time
//! is linear in the output plus the input.
use super::huffman::Decoder;

/// The largest chunk.
pub(crate) const MAX_CHUNK: usize = 32 * 1024;
const LITERALS: usize = 256;
/// Offset slots of a 32 KiB window, and the symbols of the main code.
const SLOTS: usize = 30;
const MAIN_SYMBOLS: usize = LITERALS + 8 * SLOTS;
const LENGTH_SYMBOLS: usize = 249;
const PRETREE_SYMBOLS: usize = 20;
const ALIGNED_SYMBOLS: usize = 8;
/// Longest codes.
const MAX_LEN: u32 = 16;
const MAX_PRETREE_LEN: u32 = 15;
const MAX_ALIGNED_LEN: u32 = 7;
/// Block types.
const VERBATIM: u32 = 1;
const ALIGNED: u32 = 2;
const UNCOMPRESSED: u32 = 3;
/// The file size of the E8 translation in WIM files, and the bytes at the
/// end of a chunk it leaves alone.
const E8_SIZE: i64 = 12_000_000;
const E8_TAIL: usize = 10;
/// Footer bits of each offset slot, and the formatted offset it starts at.
const FOOTER_BITS: [u32; SLOTS] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const SLOT_BASE: [u32; SLOTS] = [
    0, 1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536,
    2048, 3072, 4096, 6144, 8192, 12288, 16384, 24576,
];

const DAMAGED: &str = crate::n_!("an NTFS file compressed by Windows is damaged");

/// The bit stream.
struct Bits<'a> {
    data: &'a [u8],
    /// The next word to load.
    at: usize,
    /// Loaded bits, the next one highest.
    buffer: u64,
    /// How many bits of `buffer` are loaded.
    count: u32,
}

impl Bits<'_> {
    /// Loads words (zeros past the end) until at least 32 bits are there.
    fn fill(&mut self) {
        while self.count <= 48 {
            let word = self.data.get(self.at..self.at + 2).map_or(0, |bytes| {
                u64::from(u16::from_le_bytes([bytes[0], bytes[1]]))
            });
            self.at = self.at.saturating_add(2);
            self.buffer |= word << (48 - self.count);
            self.count += 16;
        }
    }

    /// The next `count` bits (at most 32), not consumed.
    fn peek(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        self.fill();
        // At most 32 bits.
        u32::try_from(self.buffer >> (64 - count)).unwrap_or(0)
    }

    fn consume(&mut self, count: u32) {
        self.buffer = self.buffer.checked_shl(count).unwrap_or(0);
        self.count -= count;
    }

    fn read(&mut self, count: u32) -> u32 {
        let value = self.peek(count);
        self.consume(count);
        value
    }

    fn symbol(&mut self, decoder: &Decoder) -> Result<u16, &'static str> {
        let (symbol, length) = decoder.decode(self.peek(decoder.max_len()))?;
        self.consume(length);
        Ok(symbol)
    }

    /// Moves to the bytes of an uncompressed block: past the rest of the
    /// current word, or past a whole word when the stream is aligned, and
    /// returns where the bytes start.
    fn align(&mut self) -> usize {
        // Loaded words not used yet go back.
        let unused = (self.count / 16) as usize * 2;
        let skip = if self.count.is_multiple_of(16) { 2 } else { 0 };
        self.buffer = 0;
        self.count = 0;
        self.at.saturating_sub(unused).saturating_add(skip)
    }
}

/// Code lengths read with a pretree, as changes to `lengths`.
fn read_lengths(bits: &mut Bits<'_>, lengths: &mut [u8]) -> Result<(), &'static str> {
    let mut pre = [0_u8; PRETREE_SYMBOLS];
    for length in &mut pre {
        // 4 bits.
        *length = u8::try_from(bits.read(4)).unwrap_or(0);
    }
    let pretree = Decoder::new(&pre, MAX_PRETREE_LEN)?;
    let delta = |old: u8, symbol: u16| -> Result<u8, &'static str> {
        if symbol > 16 {
            return Err(DAMAGED);
        }
        // Both below 17.
        Ok(((u16::from(old) + 17 - symbol) % 17) as u8)
    };
    let mut at = 0;
    while at < lengths.len() {
        let symbol = bits.symbol(&pretree)?;
        let (run, value) = match symbol {
            17 => (4 + bits.read(4) as usize, 0),
            18 => (20 + bits.read(5) as usize, 0),
            19 => {
                let run = 4 + bits.read(1) as usize;
                let symbol = bits.symbol(&pretree)?;
                (run, delta(lengths[at], symbol)?)
            }
            _ => (1, delta(lengths[at], symbol)?),
        };
        let run = lengths.get_mut(at..at + run).ok_or(DAMAGED)?;
        run.fill(value);
        at += run.len();
    }
    Ok(())
}

/// Decompresses the chunk `input` into `out` (as long as the chunk, at most
/// [`MAX_CHUNK`]), which it fills exactly.
pub(crate) fn decompress(input: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    if out.len() > MAX_CHUNK {
        return Err(DAMAGED);
    }
    let mut bits = Bits {
        data: input,
        at: 0,
        buffer: 0,
        count: 0,
    };
    let mut main_lengths = [0_u8; MAIN_SYMBOLS];
    let mut length_lengths = [0_u8; LENGTH_SYMBOLS];
    let mut recent = [1_usize; 3];
    let mut produced = 0;
    while produced < out.len() {
        let kind = bits.read(3);
        let size = if bits.read(1) == 1 {
            MAX_CHUNK
        } else {
            bits.read(16) as usize
        };
        if size == 0 || size > out.len() - produced {
            return Err(DAMAGED);
        }
        let end = produced + size;
        match kind {
            VERBATIM | ALIGNED => {
                let aligned = if kind == ALIGNED {
                    let mut lengths = [0_u8; ALIGNED_SYMBOLS];
                    for length in &mut lengths {
                        // 3 bits.
                        *length = u8::try_from(bits.read(3)).unwrap_or(0);
                    }
                    Some(Decoder::new(&lengths, MAX_ALIGNED_LEN)?)
                } else {
                    None
                };
                read_lengths(&mut bits, &mut main_lengths[..LITERALS])?;
                read_lengths(&mut bits, &mut main_lengths[LITERALS..])?;
                let main = Decoder::new(&main_lengths, MAX_LEN)?;
                read_lengths(&mut bits, &mut length_lengths)?;
                let lengths = Decoder::new(&length_lengths, MAX_LEN)?;
                let block = Block {
                    main: &main,
                    lengths: &lengths,
                    aligned: aligned.as_ref(),
                };
                block.decode(&mut bits, &mut out[..end], produced, &mut recent)?;
            }
            UNCOMPRESSED => {
                let mut at = bits.align();
                let header = input
                    .get(at..)
                    .and_then(|rest| rest.get(..12))
                    .ok_or(DAMAGED)?;
                for (slot, bytes) in recent.iter_mut().zip(header.as_chunks::<4>().0) {
                    *slot = usize::try_from(u32::from_le_bytes(*bytes)).map_err(|_| DAMAGED)?;
                }
                at += 12;
                let stored = input
                    .get(at..)
                    .and_then(|rest| rest.get(..size))
                    .ok_or(DAMAGED)?;
                out[produced..end].copy_from_slice(stored);
                at += size + (size & 1);
                bits.at = at;
            }
            _ => return Err(DAMAGED),
        }
        produced = end;
    }
    undo_e8(out);
    Ok(())
}

/// The codes of a verbatim or aligned offset block.
struct Block<'a> {
    main: &'a Decoder,
    lengths: &'a Decoder,
    aligned: Option<&'a Decoder>,
}

impl Block<'_> {
    /// Decodes the block from `bits` into `out[produced..]`, which it fills.
    fn decode(
        &self,
        bits: &mut Bits<'_>,
        out: &mut [u8],
        mut produced: usize,
        recent: &mut [usize; 3],
    ) -> Result<(), &'static str> {
        while produced < out.len() {
            let symbol = bits.symbol(self.main)?;
            if let Ok(literal) = u8::try_from(symbol) {
                out[produced] = literal;
                produced += 1;
                continue;
            }
            let header = usize::from(symbol) - LITERALS;
            let slot = header >> 3;
            let mut length = (header & 7) + 2;
            if length == 9 {
                length += usize::from(bits.symbol(self.lengths)?);
            }
            let offset = match slot {
                0 => recent[0],
                1 => {
                    recent.swap(0, 1);
                    recent[0]
                }
                2 => {
                    recent.swap(0, 2);
                    recent[0]
                }
                _ => {
                    let footer = FOOTER_BITS[slot];
                    let extra = match self.aligned {
                        Some(aligned) if footer >= 3 => {
                            let high = bits.read(footer - 3) << 3;
                            high + u32::from(bits.symbol(aligned)?)
                        }
                        _ => bits.read(footer),
                    };
                    // At least 3 (slot 3 and up), at most 32767.
                    let offset = (SLOT_BASE[slot] + extra - 2) as usize;
                    *recent = [offset, recent[0], recent[1]];
                    offset
                }
            };
            if offset == 0 || offset > produced || length > out.len() - produced {
                return Err(DAMAGED);
            }
            // Byte by byte: the source may overlap what is being written.
            for index in produced..produced + length {
                out[index] = out[index - offset];
            }
            produced += length;
        }
        Ok(())
    }
}

/// Turns the operands of x86 calls back into relative offsets (the E8
/// translation of LZX, with the file size of WIM files).
fn undo_e8(out: &mut [u8]) {
    if out.len() <= E8_TAIL {
        return;
    }
    let tail = out.len() - E8_TAIL;
    let mut at = 0;
    while at < tail {
        if out[at] != 0xE8 {
            at += 1;
            continue;
        }
        let field = at + 1..at + 5;
        let mut operand = [0; 4];
        operand.copy_from_slice(&out[field.clone()]);
        let absolute = i64::from(i32::from_le_bytes(operand));
        // Below 32 KiB.
        let position = i64::try_from(at).unwrap_or(i64::MAX);
        let relative = if absolute >= 0 {
            (absolute < E8_SIZE).then(|| absolute - position)
        } else {
            (absolute >= -position).then(|| absolute + E8_SIZE)
        };
        // Between -32 KiB and 12000000: fits.
        if let Some(relative) = relative.and_then(|relative| i32::try_from(relative).ok()) {
            out[field].copy_from_slice(&relative.to_le_bytes());
        }
        at += 5;
    }
}

#[cfg(test)]
#[path = "lzx_tests.rs"]
pub(crate) mod tests;

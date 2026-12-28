//! Canonical Huffman codes, as XPRESS ([`super::xpress`]) and LZX
//! ([`super::lzx`]) store them: only the code length of each symbol is
//! stored; codes are assigned shortest first, and in symbol order within a
//! length, and read most significant bit first.
//!
//! The lengths come from hostile input: a code that claims more codes than
//! its lengths allow (over-subscribed) is refused; an incomplete one is
//! accepted (an empty code too) and a bit pattern no symbol has is an error
//! when it is met. Decoding is a lookup in a table of the first
//! [`TABLE_BITS`] bits, and for longer codes a walk over at most a few
//! lengths: the time per symbol is bounded, and the table is small enough to
//! build for every chunk.

/// Bits of the first lookup.
const TABLE_BITS: u32 = 10;
/// Longest code length any format here uses.
pub(crate) const MAX_LEN: u32 = 16;

const DAMAGED: &str = crate::n_!("an NTFS file compressed by Windows is damaged");

/// A canonical Huffman code, ready to decode.
pub(crate) struct Decoder {
    /// The longest code length the code may have (the bits [`Self::decode`]
    /// looks at).
    max_len: u32,
    /// Bits of the first lookup: `TABLE_BITS`, or `max_len` when smaller.
    table_bits: u32,
    /// Indexed by the next `table_bits` bits: the symbol and its length, or
    /// length 0 when the code is longer (or unused).
    table: Vec<(u16, u8)>,
    /// For each length: the first code, how many symbols have it, and where
    /// they start in `sorted`.
    first: [u32; MAX_LEN as usize + 1],
    count: [u32; MAX_LEN as usize + 1],
    start: [u32; MAX_LEN as usize + 1],
    /// The symbols with a code, by length, then by symbol.
    sorted: Vec<u16>,
}

impl Decoder {
    /// The code of the lengths `lengths` (0: the symbol has no code), none
    /// longer than `max_len` (at most [`MAX_LEN`]).
    pub(crate) fn new(lengths: &[u8], max_len: u32) -> Result<Self, &'static str> {
        let max_len = max_len.min(MAX_LEN);
        let mut count = [0_u32; MAX_LEN as usize + 1];
        for &length in lengths {
            let length = u32::from(length);
            if length > max_len {
                return Err(DAMAGED);
            }
            count[length as usize] += 1;
        }
        count[0] = 0;
        // Kraft: no more codes of a length than are left.
        let mut left = 1_i64;
        for &symbols in &count[1..=max_len as usize] {
            left = left * 2 - i64::from(symbols);
            if left < 0 {
                return Err(DAMAGED);
            }
        }
        let mut first = [0_u32; MAX_LEN as usize + 1];
        let mut start = [0_u32; MAX_LEN as usize + 1];
        let mut code = 0_u32;
        let mut index = 0_u32;
        for length in 1..=max_len as usize {
            code = (code + count[length - 1]) << 1;
            first[length] = code;
            start[length] = index;
            index += count[length];
        }
        let mut sorted = vec![0_u16; index as usize];
        let mut next = start;
        for (symbol, &length) in lengths.iter().enumerate() {
            if length != 0 {
                let slot = &mut next[usize::from(length)];
                // Fewer than 2^16 symbols in every code here.
                sorted[*slot as usize] = u16::try_from(symbol).map_err(|_| DAMAGED)?;
                *slot += 1;
            }
        }
        let table_bits = TABLE_BITS.min(max_len);
        let mut table = vec![(0_u16, 0_u8); 1 << table_bits];
        for length in 1..=table_bits {
            let at = length as usize;
            let span = 1_usize << (table_bits - length);
            // At most 16.
            let bits = u8::try_from(length).unwrap_or(0);
            for nth in 0..count[at] {
                let symbol = sorted[(start[at] + nth) as usize];
                let from = (first[at] + nth) as usize * span;
                table[from..from + span].fill((symbol, bits));
            }
        }
        Ok(Self {
            max_len,
            table_bits,
            table,
            first,
            count,
            start,
            sorted,
        })
    }

    /// The longest code length: [`Self::decode`] looks at this many bits.
    pub(crate) fn max_len(&self) -> u32 {
        self.max_len
    }

    /// The symbol whose code starts `bits` (the next [`Self::max_len`] bits
    /// of the stream, the first one highest) and its length.
    pub(crate) fn decode(&self, bits: u32) -> Result<(u16, u32), &'static str> {
        let bits = bits & ((1 << self.max_len) - 1);
        let (symbol, length) = self.table[(bits >> (self.max_len - self.table_bits)) as usize];
        if length != 0 {
            return Ok((symbol, u32::from(length)));
        }
        for length in self.table_bits + 1..=self.max_len {
            let code = bits >> (self.max_len - length);
            let index = code.wrapping_sub(self.first[length as usize]);
            if index < self.count[length as usize] {
                return Ok((
                    self.sorted[(self.start[length as usize] + index) as usize],
                    length,
                ));
            }
        }
        Err(DAMAGED)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn canonical_codes_decode() {
        // Lengths 2, 1, 3, 3: codes 10, 0, 110, 111.
        let decoder = Decoder::new(&[2, 1, 3, 3], 3).unwrap();
        assert_eq!(decoder.decode(0b100).unwrap(), (0, 2));
        assert_eq!(decoder.decode(0b000).unwrap(), (1, 1));
        assert_eq!(decoder.decode(0b011).unwrap(), (1, 1));
        assert_eq!(decoder.decode(0b110).unwrap(), (2, 3));
        assert_eq!(decoder.decode(0b111).unwrap(), (3, 3));
        // Codes longer than the first lookup.
        let mut lengths = vec![0_u8; 20];
        lengths[0] = 1;
        for (index, length) in (2..=16).enumerate() {
            lengths[index + 1] = length;
        }
        lengths[16] = 16;
        let decoder = Decoder::new(&lengths, 16).unwrap();
        assert_eq!(decoder.decode(0).unwrap(), (0, 1));
        assert_eq!(decoder.decode(0xFFFE).unwrap(), (15, 16));
        assert_eq!(decoder.decode(0xFFFF).unwrap(), (16, 16));
        assert_eq!(decoder.decode(0xFFF0).unwrap(), (12, 13));
    }

    #[test]
    fn bad_codes_are_errors() {
        // Over-subscribed: three codes of one bit.
        assert!(Decoder::new(&[1, 1, 1], 15).is_err());
        // Longer than allowed.
        assert!(Decoder::new(&[1, 8], 7).is_err());
        // Incomplete: one code of one bit; the other half is no symbol.
        let decoder = Decoder::new(&[0, 1], 15).unwrap();
        assert_eq!(decoder.decode(0).unwrap(), (1, 1));
        assert!(decoder.decode(0x4000).is_err());
        // Empty: nothing decodes.
        let decoder = Decoder::new(&[0; 249], 16).unwrap();
        assert!(decoder.decode(0).is_err());
    }

    proptest! {
        /// Random lengths make a code or an error, and a code decodes any
        /// bits to a symbol of the right length or an error.
        #[test]
        fn random_codes_never_panic(
            lengths in prop::collection::vec(0_u8..18, 0..600),
            bits in prop::collection::vec(any::<u16>(), 1..32),
        ) {
            if let Ok(decoder) = Decoder::new(&lengths, 16) {
                for bits in bits {
                    if let Ok((symbol, length)) = decoder.decode(u32::from(bits)) {
                        prop_assert_eq!(u32::from(lengths[usize::from(symbol)]), length);
                    }
                }
            }
        }
    }
}

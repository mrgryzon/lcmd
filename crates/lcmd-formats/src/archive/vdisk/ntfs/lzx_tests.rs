//! Tests of the LZX decoder, with a test compressor that writes the block
//! types the plan asks for (the fixtures come from `wof_make.py`, checked
//! with 7-Zip).
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]

use proptest::prelude::*;

use super::super::test_codec::{Token, canonical, lengths_for, matches_in};
use super::*;

struct Output {
    out: Vec<u8>,
    bits: u64,
    count: u32,
}

impl Output {
    fn put(&mut self, value: u32, count: u32) {
        self.bits = self.bits << count | u64::from(value);
        self.count += count;
        while self.count >= 16 {
            self.count -= 16;
            self.out
                .extend_from_slice(&((self.bits >> self.count) as u16).to_le_bytes());
        }
        self.bits &= (1 << self.count) - 1;
    }

    fn code(&mut self, codes: &[u32], lengths: &[u8], symbol: usize) {
        self.put(codes[symbol], u32::from(lengths[symbol]));
    }
}

/// The E8 translation of the compressor (the inverse of [`undo_e8`]).
fn e8(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut at = 0;
    while out.len() > E8_TAIL && at < out.len() - E8_TAIL {
        if out[at] != 0xE8 {
            at += 1;
            continue;
        }
        let mut operand = [0; 4];
        operand.copy_from_slice(&out[at + 1..at + 5]);
        let relative = i64::from(i32::from_le_bytes(operand));
        let position = at as i64;
        if relative >= -position && relative < E8_SIZE {
            let absolute = if relative < E8_SIZE - position {
                relative + position
            } else {
                relative - E8_SIZE
            };
            out[at + 1..at + 5].copy_from_slice(&(absolute as i32).to_le_bytes());
        }
        at += 5;
    }
    out
}

/// Code lengths written as changes to `old` with a pretree (deltas, runs of
/// zeros, runs of one value).
fn write_lengths(output: &mut Output, new: &[u8], old: &[u8]) {
    let delta = |at: usize| u32::from((old[at] + 17 - new[at]) % 17);
    let mut symbols: Vec<(u32, Option<(u32, u32)>)> = Vec::new();
    let mut at = 0;
    while at < new.len() {
        let run = new[at..]
            .iter()
            .take_while(|&&length| length == new[at])
            .count();
        let taken = if new[at] == 0 && run >= 20 {
            let run = run.min(51);
            symbols.push((18, Some(((run - 20) as u32, 5))));
            run
        } else if new[at] == 0 && run >= 4 {
            let run = run.min(19);
            symbols.push((17, Some(((run - 4) as u32, 4))));
            run
        } else if run >= 4 {
            let run = run.min(5);
            symbols.push((19, Some(((run - 4) as u32, 1))));
            symbols.push((delta(at), None));
            run
        } else {
            symbols.push((delta(at), None));
            1
        };
        at += taken;
    }
    let mut freqs = [0_u32; PRETREE_SYMBOLS];
    for &(symbol, _) in &symbols {
        freqs[symbol as usize] += 1;
    }
    let lengths = lengths_for(&freqs, MAX_PRETREE_LEN);
    let codes = canonical(&lengths);
    for &length in &lengths {
        output.put(u32::from(length), 4);
    }
    for (symbol, extra) in symbols {
        output.code(&codes, &lengths, symbol as usize);
        if let Some((value, count)) = extra {
            output.put(value, count);
        }
    }
}

/// The slot and footer of a new offset.
fn slot_of(offset: usize) -> (usize, u32) {
    let formatted = offset as u32 + 2;
    let slot = (3..SLOTS)
        .rev()
        .find(|&slot| SLOT_BASE[slot] <= formatted)
        .unwrap();
    (slot, formatted - SLOT_BASE[slot])
}

/// A test LZX compressor: the chunk `data` in blocks of the types and sizes
/// of `plan`.
pub(crate) fn compress(data: &[u8], plan: &[(u32, usize)]) -> Vec<u8> {
    assert_eq!(
        plan.iter().map(|&(_, size)| size).sum::<usize>(),
        data.len()
    );
    let data = e8(data);
    let mut output = Output {
        out: Vec::new(),
        bits: 0,
        count: 0,
    };
    let mut recent = [1_usize; 3];
    let mut main_old = vec![0_u8; MAIN_SYMBOLS];
    let mut length_old = vec![0_u8; LENGTH_SYMBOLS];
    let mut start = 0;
    for &(kind, size) in plan {
        let end = start + size;
        output.put(kind, 3);
        if size == MAX_CHUNK {
            output.put(1, 1);
        } else {
            output.put(0, 1);
            output.put(size as u32, 16);
        }
        if kind == UNCOMPRESSED {
            output.put(0, 16 - output.count);
            for offset in recent {
                output.out.extend_from_slice(&(offset as u32).to_le_bytes());
            }
            output.out.extend_from_slice(&data[start..end]);
            if size % 2 == 1 {
                output.out.push(0);
            }
            start = end;
            continue;
        }
        let tokens = matches_in(&data, start, end, 3, 257, MAX_CHUNK - 3);
        // (main symbol, long length symbol, footer bits and value)
        let mut items = Vec::new();
        let mut main_freqs = vec![0_u32; MAIN_SYMBOLS];
        let mut length_freqs = vec![0_u32; LENGTH_SYMBOLS];
        let mut aligned_freqs = [0_u32; ALIGNED_SYMBOLS];
        for token in tokens {
            let (length, offset) = match token {
                Token::Literal(byte) => {
                    main_freqs[usize::from(byte)] += 1;
                    items.push((usize::from(byte), None, None));
                    continue;
                }
                Token::Match(length, offset) => (length, offset),
            };
            let (slot, footer) = if let Some(index) = recent.iter().position(|&r| r == offset) {
                recent.swap(0, index);
                (index, None)
            } else {
                let (slot, value) = slot_of(offset);
                recent = [offset, recent[0], recent[1]];
                (slot, Some((FOOTER_BITS[slot], value)))
            };
            let header = (length - 2).min(7);
            let symbol = LITERALS + slot * 8 + header;
            main_freqs[symbol] += 1;
            let long = (header == 7).then(|| length - 9);
            if let Some(long) = long {
                length_freqs[long] += 1;
            }
            if let Some((bits, value)) = footer
                && kind == ALIGNED
                && bits >= 3
            {
                aligned_freqs[(value & 7) as usize] += 1;
            }
            items.push((symbol, long, footer));
        }
        let main_lengths = lengths_for(&main_freqs, MAX_LEN);
        let length_lengths = lengths_for(&length_freqs, MAX_LEN);
        let aligned_lengths = lengths_for(&aligned_freqs, MAX_ALIGNED_LEN);
        if kind == ALIGNED {
            for &length in &aligned_lengths {
                output.put(u32::from(length), 3);
            }
        }
        write_lengths(
            &mut output,
            &main_lengths[..LITERALS],
            &main_old[..LITERALS],
        );
        write_lengths(
            &mut output,
            &main_lengths[LITERALS..],
            &main_old[LITERALS..],
        );
        write_lengths(&mut output, &length_lengths, &length_old);
        let (main_codes, length_codes) = (canonical(&main_lengths), canonical(&length_lengths));
        let aligned_codes = canonical(&aligned_lengths);
        for (symbol, long, footer) in items {
            output.code(&main_codes, &main_lengths, symbol);
            if let Some(long) = long {
                output.code(&length_codes, &length_lengths, long);
            }
            match footer {
                Some((bits, value)) if kind == ALIGNED && bits >= 3 => {
                    output.put(value >> 3, bits - 3);
                    output.code(&aligned_codes, &aligned_lengths, (value & 7) as usize);
                }
                Some((bits, value)) => output.put(value, bits),
                None => {}
            }
        }
        main_old = main_lengths;
        length_old = length_lengths;
        start = end;
    }
    if output.count > 0 {
        output.put(0, 16 - output.count);
    }
    output.out
}

fn decompressed(input: &[u8], len: usize) -> Result<Vec<u8>, &'static str> {
    let mut out = vec![0xAA; len];
    decompress(input, &mut out)?;
    Ok(out)
}

/// Text with x86 calls in it (0xE8 and an operand).
pub(crate) fn code(len: usize) -> Vec<u8> {
    (0_u32..)
        .flat_map(|n| {
            let mut piece = format!("fn {n:05} ").into_bytes();
            piece.push(0xE8);
            piece.extend_from_slice(&((n as i32 * 37) - 5000).to_le_bytes());
            piece.extend(std::iter::repeat_n(0x90, n as usize % 5));
            piece
        })
        .take(len)
        .collect()
}

#[test]
fn blocks_of_every_type_round_trip() {
    let data = code(MAX_CHUNK);
    for plan in [
        vec![(VERBATIM, MAX_CHUNK)],
        vec![(ALIGNED, MAX_CHUNK)],
        vec![(UNCOMPRESSED, MAX_CHUNK)],
        vec![
            (ALIGNED, 10_000),
            (UNCOMPRESSED, 1001),
            (VERBATIM, 9_999),
            (UNCOMPRESSED, 1000),
            (ALIGNED, MAX_CHUNK - 22_000),
        ],
    ] {
        let packed = compress(&data, &plan);
        assert_eq!(decompressed(&packed, MAX_CHUNK).unwrap(), data, "{plan:?}");
    }
    // Short chunks (the last of a file), down to one byte.
    for len in [1, 10, 11, 100, 5000] {
        let data = code(len);
        let packed = compress(&data, &[(VERBATIM, len)]);
        assert_eq!(decompressed(&packed, len).unwrap(), data, "{len}");
    }
}

#[test]
fn e8_operands_turn_back() {
    // An absolute operand from 0 to 12000000 becomes relative to its
    // position; a negative one at least minus its position comes from a
    // relative one near the file size; others stay.
    let mut data = vec![0_u8; 40];
    data[4] = 0xE8;
    data[5..9].copy_from_slice(&100_i32.to_le_bytes());
    data[12] = 0xE8;
    data[13..17].copy_from_slice(&(-5_i32).to_le_bytes());
    data[20] = 0xE8;
    data[21..25].copy_from_slice(&(-21_i32).to_le_bytes());
    // In the last 10 bytes: left alone.
    data[31] = 0xE8;
    data[32..36].copy_from_slice(&100_i32.to_le_bytes());
    let mut out = data.clone();
    undo_e8(&mut out);
    assert_eq!(&out[5..9], &96_i32.to_le_bytes());
    assert_eq!(&out[13..17], &(12_000_000_i32 - 5).to_le_bytes());
    assert_eq!(&out[21..25], &(-21_i32).to_le_bytes());
    assert_eq!(&out[32..36], &100_i32.to_le_bytes());
    assert_eq!(e8(&out), data);
}

#[test]
fn damaged_chunks_are_errors() {
    let data = code(MAX_CHUNK);
    let good = compress(
        &data,
        &[(VERBATIM, 20_000), (UNCOMPRESSED, MAX_CHUNK - 20_000)],
    );
    assert_eq!(decompressed(&good, MAX_CHUNK).unwrap(), data);
    // An uncompressed block cut short.
    assert_eq!(
        decompressed(&good[..good.len() - 10], MAX_CHUNK),
        Err(DAMAGED)
    );
    // A block larger than the chunk.
    assert_eq!(decompressed(&good, 19_000), Err(DAMAGED));
    // An unknown block type (0, then 4 to 7).
    for kind in [0_u8, 4, 7] {
        let mut bad = good.clone();
        bad[1] = bad[1] & 0x1F | kind << 5;
        assert_eq!(decompressed(&bad, MAX_CHUNK), Err(DAMAGED), "{kind}");
    }
    // A block of size 0.
    let mut output = Output {
        out: Vec::new(),
        bits: 0,
        count: 0,
    };
    output.put(VERBATIM, 3);
    output.put(0, 17);
    output.put(0, 12);
    assert_eq!(decompressed(&output.out, 100), Err(DAMAGED));
    // A match before the start of the chunk: a main code with only match
    // symbols of slot 3 (offset 1).
    let mut output = Output {
        out: Vec::new(),
        bits: 0,
        count: 0,
    };
    output.put(VERBATIM, 3);
    output.put(0, 1);
    output.put(100, 16);
    let mut main = vec![0_u8; MAIN_SYMBOLS];
    main[LITERALS + 3 * 8] = 1;
    main[LITERALS + 3 * 8 + 1] = 1;
    write_lengths(&mut output, &main[..LITERALS], &[0; LITERALS]);
    write_lengths(
        &mut output,
        &main[LITERALS..],
        &[0; MAIN_SYMBOLS - LITERALS],
    );
    write_lengths(&mut output, &[0; LENGTH_SYMBOLS], &[0; LENGTH_SYMBOLS]);
    output.put(0, 16);
    assert_eq!(decompressed(&output.out, 100), Err(DAMAGED));
    // A run of code lengths past the end of the code: five runs of 51
    // zeros (pretree symbol 18 with 31) over the 249 length symbols.
    let mut output = Output {
        out: Vec::new(),
        bits: 0,
        count: 0,
    };
    let mut pre = [0_u8; PRETREE_SYMBOLS];
    pre[18] = 1;
    pre[0] = 1;
    for length in pre {
        output.put(u32::from(length), 4);
    }
    // 18 (code 1) with 31: 51 zeros, five times: 255 > 249.
    for _ in 0..5 {
        output.put(1, 1);
        output.put(31, 5);
    }
    output.put(0, 16);
    let mut bits = Bits {
        data: &output.out,
        at: 0,
        buffer: 0,
        count: 0,
    };
    let mut lengths = [0_u8; LENGTH_SYMBOLS];
    assert_eq!(read_lengths(&mut bits, &mut lengths), Err(DAMAGED));
    // Larger chunks than LZX's are refused.
    assert_eq!(decompressed(&good, MAX_CHUNK + 1), Err(DAMAGED));
}

#[test]
fn uncompressed_blocks_align_like_wim() {
    // A header of 20 bits (type, flag, 16 bits of size): the other 12 bits
    // of the second word are skipped.
    let data = b"0123456789".to_vec();
    let packed = compress(&data, &[(UNCOMPRESSED, 10)]);
    assert_eq!(packed.len(), 4 + 12 + 10);
    assert_eq!(decompressed(&packed, 10).unwrap(), data);
    // A header of 4 bits (the flag set): the rest of the first word.
    let data = code(MAX_CHUNK);
    let packed = compress(&data, &[(UNCOMPRESSED, MAX_CHUNK)]);
    assert_eq!(packed.len(), 2 + 12 + MAX_CHUNK);
    assert_eq!(decompressed(&packed, MAX_CHUNK).unwrap(), data);
    // When the stream is already at a word boundary, a whole word is
    // skipped; otherwise the rest of the word (loaded words go back).
    let words: Vec<u8> = (0..16).collect();
    let mut bits = Bits {
        data: &words,
        at: 0,
        buffer: 0,
        count: 0,
    };
    bits.read(16);
    assert_eq!(bits.align(), 4);
    let mut bits = Bits {
        data: &words,
        at: 0,
        buffer: 0,
        count: 0,
    };
    bits.read(4);
    assert_eq!(bits.align(), 2);
    bits.at = 2;
    bits.read(16);
    bits.read(16);
    assert_eq!(bits.align(), 8);
}

proptest! {
    /// Random input never panics, and the output stays the chunk.
    #[test]
    fn random_input_never_panics(
        input in prop::collection::vec(any::<u8>(), 0..6000),
        len in 0_usize..(MAX_CHUNK + 10),
    ) {
        let mut out = vec![0; len];
        let _ = decompress(&input, &mut out);
        prop_assert_eq!(out.len(), len);
    }

    /// Damaged compressed chunks (flipped bytes, cut short) never panic.
    #[test]
    fn damaged_chunks_never_panic(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..16),
        cut in any::<prop::sample::Index>(),
        aligned in any::<bool>(),
    ) {
        let data = code(8000);
        let kind = if aligned { ALIGNED } else { VERBATIM };
        let mut packed = compress(&data, &[(kind, 5000), (UNCOMPRESSED, 1000), (kind, 2000)]);
        for (at, byte) in flips {
            let at = at.index(packed.len());
            packed[at] ^= byte;
        }
        packed.truncate(cut.index(packed.len() + 1));
        let mut out = vec![0; 8000];
        let _ = decompress(&packed, &mut out);
    }

    /// What the test compressor writes decompresses to what it read.
    #[test]
    fn compressed_data_round_trips(
        seed in prop::collection::vec(any::<u8>(), 1..64),
        repeat in 1_usize..8,
        len in 1_usize..MAX_CHUNK,
        split in 0_usize..MAX_CHUNK,
        aligned in any::<bool>(),
    ) {
        let data: Vec<u8> = seed
            .iter()
            .flat_map(|&byte| std::iter::repeat_n(byte, repeat))
            .cycle()
            .take(len)
            .collect();
        let kind = if aligned { ALIGNED } else { VERBATIM };
        let split = split % len;
        let plan: Vec<(u32, usize)> = if split == 0 {
            vec![(kind, len)]
        } else {
            vec![(kind, split), (UNCOMPRESSED, len - split)]
        };
        prop_assert_eq!(decompressed(&compress(&data, &plan), len).unwrap(), data);
    }
}

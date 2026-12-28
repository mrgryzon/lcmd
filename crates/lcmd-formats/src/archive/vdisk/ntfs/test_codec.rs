//! What the test compressors of XPRESS and LZX share: a greedy LZ77 parse
//! and Huffman code lengths. The fixtures come from `wof_make.py` (checked
//! with 7-Zip); these compressors make data for unit tests and proptests.
#![allow(clippy::cast_possible_truncation)]

use std::collections::{BinaryHeap, HashMap};

/// A literal byte, or a match of a length and an offset.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Token {
    Literal(u8),
    Match(usize, usize),
}

/// A greedy parse of `data[start..end]`; matches may reach back before
/// `start`, are `min_len` to `max_len` long and at most `max_offset` back.
pub(crate) fn matches_in(
    data: &[u8],
    start: usize,
    end: usize,
    min_len: usize,
    max_len: usize,
    max_offset: usize,
) -> Vec<Token> {
    fn insert<'d>(heads: &mut HashMap<&'d [u8], Vec<usize>>, data: &'d [u8], at: usize) {
        if let Some(key) = data.get(at..at + 3) {
            heads.entry(key).or_default().push(at);
        }
    }
    let mut heads: HashMap<&[u8], Vec<usize>> = HashMap::new();
    for at in start.saturating_sub(max_offset)..start {
        insert(&mut heads, data, at);
    }
    let mut tokens = Vec::new();
    let mut at = start;
    while at < end {
        let limit = max_len.min(end - at);
        let mut best = (0, 0);
        if limit >= min_len
            && let Some(candidates) = data.get(at..at + 3).and_then(|key| heads.get(key))
        {
            for &candidate in candidates.iter().rev().take(32) {
                let offset = at - candidate;
                if offset > max_offset {
                    break;
                }
                let mut length = 0;
                while length < limit && data[at + length] == data[at + length - offset] {
                    length += 1;
                }
                if length > best.0 {
                    best = (length, offset);
                }
            }
        }
        if best.0 >= min_len {
            tokens.push(Token::Match(best.0, best.1));
            for skip in 0..best.0 {
                insert(&mut heads, data, at + skip);
            }
            at += best.0;
        } else {
            tokens.push(Token::Literal(data[at]));
            insert(&mut heads, data, at);
            at += 1;
        }
    }
    tokens
}

/// [`matches_in`] over all of `data`.
pub(crate) fn matches(
    data: &[u8],
    min_len: usize,
    max_len: usize,
    max_offset: usize,
) -> Vec<Token> {
    matches_in(data, 0, data.len(), min_len, max_len, max_offset)
}

/// Huffman code lengths of at most `limit` bits for `freqs` (at least two
/// symbols get a code, so the code is complete).
pub(crate) fn lengths_for(freqs: &[u32], limit: u32) -> Vec<u8> {
    let mut freqs = freqs.to_vec();
    let mut used = freqs.iter().filter(|&&freq| freq > 0).count();
    for freq in &mut freqs {
        if used >= 2 {
            break;
        }
        if *freq == 0 {
            *freq = 1;
            used += 1;
        }
    }
    loop {
        let mut lengths = vec![0_u8; freqs.len()];
        let mut heap: BinaryHeap<(std::cmp::Reverse<u64>, usize, Vec<usize>)> = freqs
            .iter()
            .enumerate()
            .filter(|&(_, &freq)| freq > 0)
            .map(|(symbol, &freq)| (std::cmp::Reverse(u64::from(freq)), symbol, vec![symbol]))
            .collect();
        let mut tie = freqs.len();
        while heap.len() > 1 {
            let (Some((first, _, mut symbols)), Some((second, _, more))) = (heap.pop(), heap.pop())
            else {
                break;
            };
            symbols.extend(more);
            for &symbol in &symbols {
                lengths[symbol] += 1;
            }
            heap.push((std::cmp::Reverse(first.0 + second.0), tie, symbols));
            tie += 1;
        }
        if lengths.iter().all(|&length| u32::from(length) <= limit) {
            return lengths;
        }
        for freq in &mut freqs {
            if *freq > 0 {
                *freq = (*freq >> 1) | 1;
            }
        }
    }
}

/// The canonical codes of `lengths`.
pub(crate) fn canonical(lengths: &[u8]) -> Vec<u32> {
    let mut count = [0_u32; 17];
    for &length in lengths {
        count[usize::from(length)] += 1;
    }
    count[0] = 0;
    let mut next = [0_u32; 17];
    let mut code = 0;
    for length in 1..17 {
        code = (code + count[length - 1]) << 1;
        next[length] = code;
    }
    lengths
        .iter()
        .map(|&length| {
            if length == 0 {
                return 0;
            }
            let code = next[usize::from(length)];
            next[usize::from(length)] += 1;
            code
        })
        .collect()
}

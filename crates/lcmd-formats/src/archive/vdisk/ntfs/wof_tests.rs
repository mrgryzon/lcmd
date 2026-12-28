//! Tests of WOF streams: chunk tables, stored chunks, bad tables and sizes,
//! built with the test compressors of XPRESS and LZX.
#![allow(clippy::cast_possible_truncation)]

use proptest::prelude::*;

use super::super::lzx::tests::{code, compress as lzx_compress};
use super::super::xpress::tests::{compress as xpress_compress, text};
use super::*;

const ALGORITHMS: [WofAlgorithm; 4] = [
    WofAlgorithm::Xpress4K,
    WofAlgorithm::Xpress8K,
    WofAlgorithm::Xpress16K,
    WofAlgorithm::Lzx,
];

/// One chunk compressed with `algorithm` (one verbatim LZX block).
fn compress_chunk(algorithm: WofAlgorithm, chunk: &[u8]) -> Vec<u8> {
    match algorithm {
        WofAlgorithm::Lzx => lzx_compress(chunk, &[(1, chunk.len())]),
        _ => xpress_compress(chunk),
    }
}

/// The `WofCompressedData` stream of `data`: the chunk table (4-byte
/// entries), then the chunks, stored when they do not shrink.
pub(crate) fn stream(algorithm: WofAlgorithm, data: &[u8]) -> Vec<u8> {
    let chunks: Vec<Vec<u8>> = data
        .chunks(algorithm.chunk_size() as usize)
        .map(|chunk| {
            let packed = compress_chunk(algorithm, chunk);
            if packed.len() < chunk.len() {
                packed
            } else {
                chunk.to_vec()
            }
        })
        .collect();
    let mut out = Vec::new();
    let mut offset = 0;
    for chunk in &chunks[..chunks.len().saturating_sub(1)] {
        offset += chunk.len() as u32;
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for chunk in chunks {
        out.extend(chunk);
    }
    out
}

fn source(stream: &[u8]) -> impl FnMut(u64, &mut [u8]) -> io::Result<()> + '_ {
    move |at, buffer| {
        let at = usize::try_from(at).map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let bytes = stream
            .get(at..at + buffer.len())
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buffer.copy_from_slice(bytes);
        Ok(())
    }
}

/// The file of `size` bytes in `stream`, read in pieces of `piece` bytes.
fn read_all(
    algorithm: WofAlgorithm,
    stream: &[u8],
    size: u64,
    piece: usize,
) -> io::Result<Vec<u8>> {
    let mut wof = WofStream::new(algorithm, size, stream.len() as u64)?;
    let mut source = source(stream);
    let mut out = Vec::new();
    let mut buffer = vec![0; piece];
    loop {
        let count = wof.read_at(&mut source, out.len() as u64, &mut buffer)?;
        if count == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buffer[..count]);
    }
}

/// Text, a run of bytes that do not compress, more text.
fn mixed(len: usize) -> Vec<u8> {
    let mut state = 1_u64;
    let mut data = text(len / 3);
    data.extend((0..len / 3).map(|_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u8
    }));
    data.extend(code(len - data.len()));
    data
}

#[test]
fn every_algorithm_reads_back() {
    let data = mixed(100_000);
    for algorithm in ALGORITHMS {
        let packed = stream(algorithm, &data);
        assert!(packed.len() < data.len(), "{algorithm:?}");
        for piece in [1, 1000, 4096, 1 << 20] {
            assert_eq!(
                read_all(algorithm, &packed, data.len() as u64, piece).unwrap(),
                data,
                "{algorithm:?} {piece}"
            );
        }
        // Reads at any offset, backwards.
        let mut wof = WofStream::new(algorithm, data.len() as u64, packed.len() as u64).unwrap();
        let mut source = source(&packed);
        for position in (0..data.len()).rev().step_by(7919) {
            let mut byte = [0];
            assert_eq!(
                wof.read_at(&mut source, position as u64, &mut byte)
                    .unwrap(),
                1
            );
            assert_eq!(byte[0], data[position]);
        }
        // Past the end: nothing.
        let mut buffer = [0; 10];
        assert_eq!(
            wof.read_at(&mut source, data.len() as u64, &mut buffer)
                .unwrap(),
            0
        );
    }
}

#[test]
fn stored_chunks_read_as_they_are() {
    // Nothing compresses: every chunk is stored, and the stream is the data
    // after its table.
    let data = mixed(30_000)[10_000..20_000].to_vec();
    for algorithm in [WofAlgorithm::Xpress4K, WofAlgorithm::Lzx] {
        let packed = stream(algorithm, &data);
        let chunks = data.len().div_ceil(algorithm.chunk_size() as usize);
        assert_eq!(packed.len(), data.len() + 4 * (chunks - 1));
        assert_eq!(
            read_all(algorithm, &packed, data.len() as u64, 777).unwrap(),
            data
        );
    }
    // One chunk, no table.
    let packed = stream(WofAlgorithm::Xpress8K, &data[..100]);
    assert_eq!(packed, &data[..100]);
    assert_eq!(
        read_all(WofAlgorithm::Xpress8K, &packed, 100, 7).unwrap(),
        &data[..100]
    );
}

#[test]
fn files_over_4_gib_have_8_byte_entries() {
    // 5 GiB of LZX chunks, all alike but the last (1000 bytes): the stream
    // is made up on the fly, so nothing that large exists.
    let chunk = code(32768);
    let last = code(1000);
    let packed = lzx_compress(&chunk, &[(1, chunk.len())]);
    let packed_last = lzx_compress(&last, &[(1, last.len())]);
    let size = (5_u64 << 30) + 1000;
    let chunks = size.div_ceil(32768);
    let table = (chunks - 1) * 8;
    let one = packed.len() as u64;
    let stored = table + (chunks - 1) * one + packed_last.len() as u64;
    let mut source = |at: u64, buffer: &mut [u8]| -> io::Result<()> {
        for (index, byte) in buffer.iter_mut().enumerate() {
            let at = at + index as u64;
            *byte = if at < table {
                ((at / 8 + 1) * one).to_le_bytes()[(at % 8) as usize]
            } else if at - table < (chunks - 1) * one {
                packed[((at - table) % one) as usize]
            } else {
                packed_last[(at - table - (chunks - 1) * one) as usize]
            };
        }
        Ok(())
    };
    let mut wof = WofStream::new(WofAlgorithm::Lzx, size, stored).unwrap();
    let mut buffer = vec![0; 32768];
    for index in [0, 1, chunks / 2, chunks - 2] {
        let count = wof
            .read_at(&mut source, index * 32768, &mut buffer)
            .unwrap();
        assert_eq!(count, 32768);
        assert_eq!(buffer, chunk, "{index}");
    }
    let count = wof
        .read_at(&mut source, (chunks - 1) * 32768, &mut buffer)
        .unwrap();
    assert_eq!(&buffer[..count], last.as_slice());
    // Read with 4-byte entries (a file of 4 GiB less a byte), the same
    // stream is wrong.
    assert_eq!(
        WofStream::new(WofAlgorithm::Lzx, (4 << 30) - 1, stored)
            .unwrap()
            .read_at(&mut source, 32768, &mut buffer)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn bad_chunk_tables_are_errors() {
    let data = text(20_000);
    let algorithm = WofAlgorithm::Xpress4K;
    let good = stream(algorithm, &data);
    let size = data.len() as u64;
    let error = |packed: &[u8], size: u64| {
        read_all(algorithm, packed, size, 4096)
            .unwrap_err()
            .to_string()
    };
    let entry = |packed: &[u8], index: usize| {
        u32::from_le_bytes(packed[4 * index..4 * index + 4].try_into().unwrap())
    };
    let set = |packed: &mut [u8], index: usize, value: u32| {
        packed[4 * index..4 * index + 4].copy_from_slice(&value.to_le_bytes());
    };
    assert_eq!(read_all(algorithm, &good, size, 4096).unwrap(), data);
    // Offsets out of order.
    let mut bad = good.clone();
    let (first, second) = (entry(&bad, 0), entry(&bad, 1));
    set(&mut bad, 0, second);
    set(&mut bad, 1, first);
    assert!(error(&bad, size).contains("chunk table"));
    // Two chunks at one place (an empty chunk).
    let mut bad = good.clone();
    set(&mut bad, 1, first);
    assert!(error(&bad, size).contains("chunk table"));
    // An entry past the stream.
    let mut bad = good.clone();
    set(&mut bad, 3, good.len() as u32);
    assert!(error(&bad, size).contains("chunk table"));
    set(&mut bad, 3, u32::MAX);
    assert!(error(&bad, size).contains("chunk table"));
    // A chunk that stores more than its data (entries 4096 apart and more).
    let mut bad = good.clone();
    bad.extend(vec![0; 10_000]);
    set(&mut bad, 1, first + 5000);
    assert!(error(&bad, size).contains("chunk table"));
    // A table longer than the stream: a huge size.
    for size in [u64::MAX, 1 << 40, 1 << 33] {
        assert!(error(&good, size).contains("chunk table"), "{size}");
    }
    // The stream cut short: the table no longer fits, or the last chunk is
    // short.
    assert!(error(&good[..10], size).contains("chunk table"));
    assert!(
        read_all(algorithm, &good[..good.len() - 200], size, 4096)
            .map_or(true, |read| read != data)
    );
    // Damaged chunk data.
    let mut bad = good.clone();
    let at = entry(&bad, 1) as usize + 16 + 4 * 4;
    bad[at..at + 300].fill(0x11);
    assert!(read_all(algorithm, &bad, size, 4096).is_err());
}

#[test]
fn size_mismatches_are_errors() {
    let data = text(20_000);
    for algorithm in ALGORITHMS {
        let good = stream(algorithm, &data);
        let size = data.len() as u64;
        // A file larger or smaller than its chunks: the table or the last
        // chunk does not fit, or decodes to another size.
        for other in [size + 1, size - 1, size + algorithm.chunk_size(), size / 2] {
            let read = read_all(algorithm, &good, other, 4096);
            assert!(
                read.as_ref().is_err() || read.as_ref().unwrap() != &data,
                "{algorithm:?} {other}"
            );
            if let Ok(read) = read {
                assert_eq!(read.len() as u64, other, "{algorithm:?}");
            }
        }
        // An empty file has no chunks: nothing to read.
        assert_eq!(read_all(algorithm, &[], 0, 4096).unwrap(), b"");
        // A file with data has at least a byte per chunk.
        assert!(WofStream::new(algorithm, 1, 0).is_err());
    }
}

#[test]
fn algorithms_have_their_numbers_and_chunks() {
    for (id, algorithm) in [(0, ALGORITHMS[0]), (1, ALGORITHMS[3]), (2, ALGORITHMS[1])] {
        assert_eq!(WofAlgorithm::from_id(id), Some(algorithm));
    }
    assert_eq!(WofAlgorithm::from_id(3), Some(WofAlgorithm::Xpress16K));
    assert_eq!(WofAlgorithm::from_id(4), None);
    assert_eq!(WofAlgorithm::Xpress16K.name(), "XPRESS16K");
    assert_eq!(WofAlgorithm::Lzx.chunk_size(), 32768);
}

proptest! {
    /// Random streams and sizes never panic; what reads stays within the
    /// size and each read within a chunk.
    #[test]
    fn random_streams_never_panic(
        packed in prop::collection::vec(any::<u8>(), 0..3000),
        size in prop_oneof![0_u64..100_000, any::<u64>()],
        algorithm in 0_u32..4,
        positions in prop::collection::vec(any::<u64>(), 1..8),
    ) {
        let algorithm = WofAlgorithm::from_id(algorithm).unwrap();
        if let Ok(mut wof) = WofStream::new(algorithm, size, packed.len() as u64) {
            let mut source = source(&packed);
            let mut buffer = vec![0; 40_000];
            for position in positions {
                let position = position % size.saturating_add(1);
                if let Ok(count) = wof.read_at(&mut source, position, &mut buffer) {
                    prop_assert!(count as u64 <= algorithm.chunk_size());
                    prop_assert!(position + count as u64 <= size);
                }
            }
        }
    }

    /// Byte flips in a valid stream (table and chunks) never panic.
    #[test]
    fn damaged_streams_never_panic(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..16),
        algorithm in 0_u32..4,
    ) {
        let algorithm = WofAlgorithm::from_id(algorithm).unwrap();
        let data = mixed(40_000);
        let mut packed = stream(algorithm, &data);
        for (at, byte) in flips {
            let at = at.index(packed.len());
            packed[at] ^= byte;
        }
        if let Ok(read) = read_all(algorithm, &packed, data.len() as u64, 5000) {
            prop_assert_eq!(read.len(), data.len());
        }
    }
}

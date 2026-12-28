use std::io::{Cursor, Write as _};

use proptest::prelude::*;

use super::*;

fn compress(codec: Codec, data: &[u8]) -> Vec<u8> {
    match codec {
        Codec::None => data.to_vec(),
        Codec::Gzip => {
            let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        }
        Codec::Bzip2 => {
            let mut out = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        }
        Codec::Xz => {
            let mut out = liblzma::write::XzEncoder::new(Vec::new(), 0);
            out.write_all(data).unwrap();
            out.finish().unwrap()
        }
        Codec::Zstd => zstd::stream::encode_all(data, 1).unwrap(),
    }
}

/// Gives a few bytes at a time, so signatures meet the ends of reads.
struct Trickle(Cursor<Vec<u8>>);

impl Read for Trickle {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = buffer.len().min(3);
        self.0.read(&mut buffer[..len])
    }
}

fn read(codec: Codec, bytes: &[u8]) -> (Vec<u8>, io::Result<usize>) {
    let mut reader = Streams::new(codec, Trickle(Cursor::new(bytes.to_vec())), None).unwrap();
    let mut out = Vec::new();
    let result = reader.read_to_end(&mut out);
    if result.as_ref().is_err_and(is_trailing_data) {
        // Never the end of the file, however often it is read.
        assert!(is_trailing_data(&reader.read(&mut [0]).unwrap_err()));
    }
    (out, result)
}

#[test]
fn all_streams_are_read_and_what_follows_them_is_told_apart() {
    for codec in Codec::COMPRESSED {
        let (one, two) = (compress(codec, b"one "), compress(codec, b"two"));
        let empty = compress(codec, b"");
        let whole = [&one[..], &empty, &two].concat();
        let good = |tail: &[u8]| {
            let (out, result) = read(codec, &[&whole, tail].concat());
            assert_eq!(result.unwrap(), 7, "{codec:?} {tail:?}");
            assert_eq!(out, b"one two", "{codec:?} {tail:?}");
        };
        good(b"");
        good(&[0]);
        good(&vec![0; 70_000]);
        for tail in [&b"x"[..], b"\0\0\0\0x", &one[..1], &[0, 0x1f, 0x8b]] {
            let (out, result) = read(codec, &[&whole, tail].concat());
            assert!(is_trailing_data(&result.unwrap_err()), "{codec:?} {tail:?}");
            assert_eq!(out, b"one two", "{codec:?} {tail:?}");
        }
        for cut in one.len() + codec.magic().len()..one.len() + two.len() {
            let (_, result) = read(codec, &[&one[..], &two].concat()[..cut]);
            assert!(!is_trailing_data(&result.unwrap_err()), "{codec:?} {cut}");
        }
        // Padding between streams is legal in xz files only.
        for (zeros, legal) in [(4, codec == Codec::Xz), (3, false)] {
            let (_, result) = read(codec, &[&one[..], &vec![0; zeros], &two].concat());
            assert_eq!(result.is_ok(), legal, "{codec:?} {zeros}");
        }
        assert!(read(codec, b"").1.is_err(), "{codec:?} empty file");
    }
}

#[test]
fn skippable_zstandard_frames_are_no_trailing_data() {
    let mut bytes = compress(Codec::Zstd, b"one ");
    bytes.extend([0x5E, 0x2A, 0x4D, 0x18, 3, 0, 0, 0, 1, 2, 3]);
    bytes.extend(compress(Codec::Zstd, b"two"));
    bytes.extend([0x50, 0x2A, 0x4D, 0x18, 0, 0, 0, 0]);
    let (out, result) = read(Codec::Zstd, &bytes);
    result.unwrap();
    assert_eq!(out, b"one two");
}

proptest! {
    /// Damaged files: no panic, and an end.
    #[test]
    fn damaged_streams_never_panic(
        codec in prop::sample::select(Codec::COMPRESSED.to_vec()),
        parts in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..200), 1..4),
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..4),
        cut in any::<prop::sample::Index>(),
    ) {
        let mut bytes: Vec<u8> = parts.iter().flat_map(|part| compress(codec, part)).collect();
        prop_assert_eq!(read(codec, &bytes).0, parts.concat());
        for (at, value) in flips {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        bytes.truncate(cut.index(bytes.len() + 1));
        let mut reader = Streams::new(codec, &bytes[..], None).unwrap().take(16 << 20);
        let _ = io::copy(&mut reader, &mut io::sink());
    }
}

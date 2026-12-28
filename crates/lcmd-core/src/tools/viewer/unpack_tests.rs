//! Unpacking a single compressed file for the viewer: the data is untrusted.

use proptest::prelude::*;

use super::*;
use crate::vfs::archive::{is_memory_limit, single_compressed};

fn compress(codec: Codec, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    match codec {
        Codec::None => out.extend_from_slice(data),
        Codec::Gzip => {
            let mut writer = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
            writer.write_all(data).unwrap();
        }
        Codec::Bzip2 => {
            let mut writer = bzip2::write::BzEncoder::new(&mut out, bzip2::Compression::fast());
            writer.write_all(data).unwrap();
        }
        Codec::Xz => {
            let mut writer = liblzma::write::XzEncoder::new(&mut out, 1);
            writer.write_all(data).unwrap();
        }
        Codec::Zstd => out = zstd::encode_all(data, 1).unwrap(),
    }
    out
}

fn unpack(packed: &[u8], codec: Codec, limit: u64) -> io::Result<(Vec<u8>, bool, bool)> {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), packed).unwrap();
    let (copy, damaged) = SpooledFile::unpack(file.path(), codec, limit, &CancelToken::default())?;
    let path = copy.path().to_path_buf();
    let content = std::fs::read(&path).unwrap();
    let cut = copy.truncated();
    drop(copy);
    assert!(!path.exists(), "nothing is left behind");
    Ok((content, cut, damaged.is_some()))
}

fn text() -> Vec<u8> {
    (0..20_000)
        .flat_map(|n| format!("line {n}\\n").into_bytes())
        .collect()
}

#[test]
fn every_single_compressed_file_is_unpacked_up_to_the_limit() {
    let text = text();
    for codec in Codec::COMPRESSED {
        let packed = compress(codec, &text);
        assert_eq!(single_compressed("app.log.1.packed", &packed), Some(codec));
        for name in ["a.tar.gz", "a.TGZ", "a.tar.xz", "a.tar.zst", "a.tbz2"] {
            assert_eq!(single_compressed(name, &packed), None, "{name}");
        }
        assert_eq!(
            unpack(&packed, codec, 1 << 30).unwrap(),
            (text.clone(), false, false),
            "{codec:?}"
        );
        let (content, cut, damaged) = unpack(&packed, codec, 100).unwrap();
        assert_eq!(
            (content.as_slice(), cut, damaged),
            (&text[..100], true, false)
        );
    }
    assert_eq!(single_compressed("a.gz", b"plain text"), None);
}

/// `hello\n` as xz, its block header saying a dictionary of the size that the
/// property byte `dictionary` stands for.
fn xz_declaring(dictionary: u8) -> Vec<u8> {
    let mut data = vec![
        0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x01, 0x69, 0x22, 0xde, 0x36, 0x02, 0x00, 0x21,
        0x01, 0x0c, 0x00, 0x00, 0x00, 0x8f, 0x98, 0x41, 0x9c, 0x01, 0x00, 0x05, 0x68, 0x65, 0x6c,
        0x6c, 0x6f, 0x0a, 0x00, 0x00, 0x00, 0x20, 0x30, 0x3a, 0x36, 0x00, 0x01, 0x1a, 0x06, 0xc5,
        0xea, 0xc8, 0x79, 0x90, 0x42, 0x99, 0x0d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, 0x59, 0x5a,
    ];
    // The LZMA2 property and the checksum of the block header.
    data[16] = dictionary;
    let checksum = crc32fast::hash(&data[12..20]);
    data[20..24].copy_from_slice(&checksum.to_le_bytes());
    data
}

/// `hello\n` as a Zstandard frame whose window descriptor is `window`.
fn zstd_declaring(window: u8) -> Vec<u8> {
    let mut data = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, window, 0x31, 0x00, 0x00];
    data.extend_from_slice(b"hello\n");
    data
}

#[test]
fn a_file_that_asks_for_a_huge_dictionary_is_refused() {
    // xz: 64 MiB (`xz -9`) and 128 MiB; Zstandard: 128 MiB (`--long=27`).
    for (codec, packed) in [
        (Codec::Xz, xz_declaring(28)),
        (Codec::Xz, xz_declaring(30)),
        (Codec::Zstd, zstd_declaring(0x88)),
    ] {
        assert_eq!(
            unpack(&packed, codec, 1 << 20).unwrap(),
            (b"hello\n".to_vec(), false, false),
            "{codec:?}"
        );
    }
    // xz: 192 MiB, 1.5 GiB and 4 GiB; Zstandard: 160 MiB, 1.5 and 3.75 GiB.
    for (codec, packed) in [
        (Codec::Xz, xz_declaring(31)),
        (Codec::Xz, xz_declaring(37)),
        (Codec::Xz, xz_declaring(40)),
        (Codec::Zstd, zstd_declaring(0x8a)),
        (Codec::Zstd, zstd_declaring(0xa4)),
        (Codec::Zstd, zstd_declaring(0xaf)),
    ] {
        assert_eq!(single_compressed("app.log.packed", &packed), Some(codec));
        let error = unpack(&packed, codec, 1 << 20).unwrap_err();
        assert!(is_memory_limit(&error), "{codec:?}: {error}");
    }
    // In a later stream: what came before it is shown.
    let mut packed = xz_declaring(12);
    packed.extend_from_slice(&xz_declaring(37));
    let (content, _, damaged) = unpack(&packed, Codec::Xz, 1 << 20).unwrap();
    assert_eq!((content.as_slice(), damaged), (&b"hello\n"[..], true));
}

#[test]
fn an_lzma_file_is_not_unpacked_at_all() {
    // The old `.lzma` format declaring 1.5 GiB: no decoder of the viewer.
    let mut packed = vec![0x5d, 0x00, 0x00, 0x00, 0x60];
    packed.extend_from_slice(&[0xff; 8]);
    packed.extend_from_slice(&[0; 16]);
    assert_eq!(single_compressed("app.log.lzma", &packed), None);
}

#[test]
fn a_damaged_file_gives_what_can_be_read_or_an_error() {
    let text = text();
    for codec in Codec::COMPRESSED {
        let packed = compress(codec, &text);
        // Cut short: the start of the text, if the format gives any of it.
        if let Ok((content, _, damaged)) = unpack(&packed[..packed.len() / 2], codec, 1 << 30) {
            assert!(damaged, "{codec:?}");
            assert!(text.starts_with(&content), "{codec:?}");
        }
        // Something else behind the data: all of it, and the error.
        let mut trailing = packed.clone();
        trailing.extend_from_slice(b"garbage");
        let (content, _, damaged) = unpack(&trailing, codec, 1 << 30).unwrap();
        assert_eq!((content, damaged), (text.clone(), true), "{codec:?}");
        // Only the signature.
        let mut broken = codec.magic().to_vec();
        broken.extend_from_slice(&[0xff; 16]);
        assert!(unpack(&broken, codec, 1 << 30).is_err(), "{codec:?}");
    }
    let (content, cut, damaged) = unpack(&compress(Codec::Gzip, b""), Codec::Gzip, 10).unwrap();
    assert_eq!((content.len(), cut, damaged), (0, false, false));
}

#[test]
fn a_bomb_stops_at_the_limit() {
    let zeros = vec![0; 64 * 1024 * 1024];
    for codec in Codec::COMPRESSED {
        let (content, cut, _) = unpack(&compress(codec, &zeros), codec, 1 << 20).unwrap();
        assert_eq!((content.len(), cut), (1 << 20, true), "{codec:?}");
    }
}

#[test]
fn a_cancelled_unpacking_stops() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), compress(Codec::Gzip, &text())).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let error = SpooledFile::unpack(file.path(), Codec::Gzip, 100, &cancel).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Flipped and cut data: no panic, never more than the limit.
    #[test]
    fn corrupt_data_stays_within_the_limit(
        which in 0_usize..4,
        flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 0..6),
        keep in any::<usize>(),
    ) {
        let codec = Codec::COMPRESSED[which];
        let mut packed = compress(codec, &text()[..4000]);
        for (at, byte) in flips {
            let at = at % packed.len();
            packed[at] ^= byte;
        }
        packed.truncate(1 + keep % packed.len());
        if let Ok((content, ..)) = unpack(&packed, codec, 5000) {
            prop_assert!(content.len() <= 5000);
        }
    }
}

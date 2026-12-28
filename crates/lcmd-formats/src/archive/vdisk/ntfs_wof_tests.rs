//! Files compressed by Windows' WOF (`ntfs-wof.img`, made by `ntfs_tree.py
//! wof` with `wof_make.py`, checked with 7-Zip): every algorithm, stored
//! chunks, damaged chunks and chunk tables.
#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;
use std::ops::Range;

use proptest::prelude::*;

use super::tests::{exercise, find, open, read, record_of, scan, sha256};
use super::*;
use crate::archive::vdisk::test_fixtures as fixtures;

fn volume() -> Vec<u8> {
    fixtures::vdisk("ntfs-wof.img")
}

/// The files of the fixture and the SHA-256 of the data `wof_make.py`
/// compressed (which 7-Zip decoded from the volume when `generate.sh` made
/// it).
fn digests() -> Vec<(&'static str, &'static str)> {
    include_str!("../../../tests/fixtures/vdisk/ntfs-wof.sha256")
        .lines()
        .map(|line| line.split_once("  ").expect("digest  path"))
        .map(|(digest, path)| (path, digest))
        .collect()
}

fn ntfs(volume: &[u8]) -> NtfsFs {
    NtfsFs::open(&mut Cursor::new(volume), volume.len() as u64).unwrap()
}

/// Where the `WofCompressedData` stream of the file `path` lies in the
/// volume.
fn stored_ranges(volume: &[u8], path: &str) -> Vec<Range<usize>> {
    let fs = ntfs(volume);
    let entries = scan(&fs, volume);
    let entry = find(&entries, path);
    let mut cursor = Cursor::new(volume);
    let mut reader = Volume::new(&mut cursor, fs.len, fs.geometry);
    let stream = fs
        .layout(&mut reader, entry.file, Some(WOF_STREAM))
        .unwrap();
    match stream.layout {
        Layout::Extents(extents) => extents
            .iter()
            .filter_map(|extent| {
                let at = extent.at? as usize;
                Some(at..at + extent.len as usize)
            })
            .collect(),
        // Small enough to lie in the file record.
        Layout::Resident(_) => Vec::new(),
        other => panic!("{path}: {other:?}"),
    }
}

/// The byte at `offset` of the `WofCompressedData` stream of `path`.
fn stored_byte(volume: &[u8], path: &str, offset: usize) -> usize {
    stored_ranges(volume, path)
        .into_iter()
        .flatten()
        .nth(offset)
        .unwrap()
}

#[test]
fn every_algorithm_reads_like_7zip() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let digests = digests();
    assert_eq!(digests.len(), 9);
    for (path, digest) in digests {
        let entry = find(&entries, path);
        let algorithm = path.split('/').next().unwrap();
        assert_eq!(
            entry.reparse.as_deref(),
            Some(format!("Compressed by Windows (WOF, {algorithm})").as_str())
        );
        let data = read(fs.as_ref(), &volume, entry).unwrap();
        assert_eq!(data.len() as u64, entry.size, "{path}");
        assert_eq!(sha256(&data), digest, "{path}");
    }
    let data = |path: &str| read(fs.as_ref(), &volume, find(&entries, path)).unwrap();
    assert!(data("LZX/text.txt").starts_with(b"wof 00000 the quick brown fox"));
    assert_eq!(data("XPRESS16K/small.txt").len(), 1000);
    assert_eq!(data("LZX/code.bin")[10], 0xE8);
}

#[test]
fn wof_files_read_at_any_offset() {
    let volume = volume();
    let fs = ntfs(&volume);
    let entries = scan(&fs, &volume);
    for (path, _) in digests() {
        let entry = find(&entries, path);
        let whole = read(&fs, &volume, entry).unwrap();
        let mut reader = fs
            .open_data(Box::new(Cursor::new(volume.clone())), entry.file, None)
            .unwrap()
            .0;
        let size = entry.size;
        let mut offsets = vec![0, 1, 4095, 4096, 8191, 16_384, 32_767, 32_768, 40_000];
        offsets.extend([size - 1, size, size + 10, 7, 20_000, 33_333, 12_345]);
        for offset in offsets {
            assert_eq!(reader.seek(SeekFrom::Start(offset)).unwrap(), offset);
            let mut read = Vec::new();
            reader.by_ref().take(5000).read_to_end(&mut read).unwrap();
            let from = (offset as usize).min(whole.len());
            let to = (from + 5000).min(whole.len());
            assert!(read == whole[from..to], "{path} at {offset}");
        }
    }
}

/// The compressed data is the file's data, not a stream of its own; other
/// named streams of the file are listed and read.
#[test]
fn the_compressed_stream_is_not_listed() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let entry = find(&entries, "XPRESS4K/streams.txt");
    let extended = fs.extended(&mut Cursor::new(&volume), entry.file).unwrap();
    let names: Vec<&str> = extended
        .streams()
        .iter()
        .map(|stream| stream.name.as_str())
        .collect();
    assert_eq!(names, ["Zone.Identifier"]);
    let mut zone = Vec::new();
    fs.open_stream(
        Box::new(Cursor::new(volume.clone())),
        entry.file,
        "Zone.Identifier",
    )
    .unwrap()
    .read_to_end(&mut zone)
    .unwrap();
    assert!(zone.starts_with(b"[ZoneTransfer]"));
    let text = find(&entries, "LZX/text.txt");
    let extended = fs.extended(&mut Cursor::new(&volume), text.file).unwrap();
    assert_eq!(extended.streams().len(), 0);
}

#[test]
fn damaged_chunks_fail_and_say_so() {
    let original = volume();
    for path in [
        "XPRESS4K/text.txt",
        "XPRESS16K/text.txt",
        "LZX/text.txt",
        "LZX/code.bin",
    ] {
        let mut volume = original.clone();
        // The Huffman table of an XPRESS chunk (the first after the table
        // of 4-byte entries), or the start of the bit stream of an LZX one:
        // every code length 1 is too many codes.
        let table = if path.starts_with("LZX") { 8 } else { 4 * 4 };
        for offset in table..table + 200 {
            let at = stored_byte(&volume, path, offset);
            volume[at] = 0x11;
        }
        let fs = open(&volume).unwrap();
        let entries = scan(fs.as_ref(), &volume);
        let error = read(fs.as_ref(), &volume, find(&entries, path)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{path}");
        assert_eq!(
            error.to_string(),
            "an NTFS file compressed by Windows is damaged",
            "{path}"
        );
        // The other files still read.
        let other = if path == "LZX/text.txt" {
            "XPRESS8K/text.txt"
        } else {
            "LZX/text.txt"
        };
        assert!(read(fs.as_ref(), &volume, find(&entries, other)).is_ok());
    }
}

/// A change made to a copy of the fixture.
type Damage<'a> = &'a dyn Fn(&mut Vec<u8>);

#[test]
fn bad_chunk_tables_fail_and_say_so() {
    let original = volume();
    let path = "XPRESS4K/text.txt";
    let entry = |volume: &mut Vec<u8>, index: usize, value: u32| {
        for (offset, byte) in value.to_le_bytes().into_iter().enumerate() {
            let at = stored_byte(volume, path, 4 * index + offset);
            volume[at] = byte;
        }
    };
    let value = |volume: &[u8], index: usize| {
        u32::from_le_bytes(std::array::from_fn(|offset| {
            volume[stored_byte(volume, path, 4 * index + offset)]
        }))
    };
    let (first, second) = (value(&original, 0), value(&original, 1));
    let cases: [Damage<'_>; 4] = [
        // Out of order.
        &|volume| {
            entry(volume, 0, second);
            entry(volume, 1, first);
        },
        // Past the end of the stream.
        &|volume| entry(volume, 2, 1 << 20),
        &|volume| entry(volume, 3, u32::MAX),
        // A chunk that stores more than its 4 KiB.
        &|volume| entry(volume, 0, 4097),
    ];
    for case in cases {
        let mut volume = original.clone();
        case(&mut volume);
        let fs = open(&volume).unwrap();
        let entries = scan(fs.as_ref(), &volume);
        let error = read(fs.as_ref(), &volume, find(&entries, path)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("chunk table"), "{error}");
    }
}

/// The record at `record` with its update sequence applied (its attributes
/// may cross the end of its first sector).
fn fixed(volume: &[u8], record: usize) -> Vec<u8> {
    let mut fixed = volume[record..record + 1024].to_vec();
    let usa = usize::from(le16(&fixed, 4));
    for sector in 1..usize::from(le16(&fixed, 6)) {
        let value = usa + 2 * sector;
        let original = [fixed[value], fixed[value + 1]];
        fixed[sector * 512 - 2..sector * 512].copy_from_slice(&original);
    }
    fixed
}

/// The offset (from the start of its record) of the attribute of `kind`
/// (named `name`, or unnamed) in the record at `record`, if it has one.
fn find_attribute(volume: &[u8], record: usize, kind: u32, name: &str) -> Option<usize> {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let record = fixed(volume, record);
    let mut at = usize::from(le16(&record, 0x14));
    while at + 16 < 1024 {
        let length = le32(&record, at + 4) as usize;
        if le32(&record, at) == 0xFFFF_FFFF || length == 0 {
            return None;
        }
        let from = at + usize::from(le16(&record, at + 0x0A));
        let named = record.get(from..from + 2 * usize::from(record[at + 9]))?;
        if le32(&record, at) == kind && named == name.as_slice() {
            return Some(at);
        }
        at += length;
    }
    None
}

/// A value read from the record at `record` (`at` bytes into it, update
/// sequence applied).
fn record_le(volume: &[u8], record: usize, at: usize, len: usize) -> u64 {
    let record = fixed(volume, record);
    let mut bytes = [0; 8];
    bytes[..len].copy_from_slice(&record[at..at + len]);
    u64::from_le_bytes(bytes)
}

/// Writes `bytes` `at` bytes into the record at `record` (not over the
/// update sequence numbers at the ends of its sectors).
fn patch(volume: &mut [u8], record: usize, at: usize, bytes: &[u8]) {
    assert!(
        (at..at + bytes.len()).all(|offset| offset % 512 < 510),
        "a field over an update sequence number"
    );
    volume[record + at..record + at + bytes.len()].copy_from_slice(bytes);
}

/// The record of the WOF file compressed with the algorithm `id`.
fn wof_record(volume: &[u8], id: u32) -> usize {
    (super::tests::mft(volume)..volume.len() - 1024)
        .step_by(1024)
        .find(|&at| {
            volume[at..at + 4] == *b"FILE"
                && find_attribute(volume, at, REPARSE_POINT, "").is_some_and(|point| {
                    let value = point + record_le(volume, at, point + 0x14, 2) as usize;
                    record_le(volume, at, value, 4) == 0x8000_0017
                        && record_le(volume, at, value + 20, 4) == u64::from(id)
                })
        })
        .expect("no such file")
}

#[test]
fn size_mismatches_fail() {
    let original = volume();
    let path = "XPRESS8K/text.txt";
    let expected = {
        let fs = open(&original).unwrap();
        read(
            fs.as_ref(),
            &original,
            find(&scan(fs.as_ref(), &original), path),
        )
        .unwrap()
    };
    // The only file compressed with XPRESS8K (algorithm 2).
    let record = wof_record(&original, 2);
    // The size of the file (the unnamed stream) larger or smaller than the
    // chunks hold.
    for size in [30_001_u64, 29_999, 30_000 + 8192, 8192, 1 << 40] {
        let mut volume = original.clone();
        let data = find_attribute(&volume, record, DATA, "").unwrap();
        for field in [0x30, 0x38] {
            patch(&mut volume, record, data + field, &size.to_le_bytes());
        }
        let fs = open(&volume).unwrap();
        let entries = scan(fs.as_ref(), &volume);
        let entry = find(&entries, path);
        assert_eq!(entry.size, size);
        match read(fs.as_ref(), &volume, entry) {
            Ok(read) => {
                assert_eq!(read.len() as u64, size);
                assert_ne!(read, expected, "{size}");
            }
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{size}"),
        }
    }
    // A compressed stream cut short.
    let mut volume = original.clone();
    let stored = find_attribute(&volume, record, DATA, WOF_STREAM).unwrap();
    let length = record_le(&volume, record, stored + 0x30, 8);
    patch(
        &mut volume,
        record,
        stored + 0x30,
        &(length - 100).to_le_bytes(),
    );
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    assert!(read(fs.as_ref(), &volume, find(&entries, path)).map_or(true, |read| read != expected));
}

/// A WOF file without its compressed stream is damaged; its other streams
/// still read.
#[test]
fn a_missing_compressed_stream_is_an_error() {
    let mut volume = volume();
    let record = wof_record(&volume, 2);
    let stored = find_attribute(&volume, record, DATA, WOF_STREAM).unwrap();
    let name = stored + record_le(&volume, record, stored + 0x0A, 2) as usize;
    patch(&mut volume, record, name, b"X");
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let entry = find(&entries, "XPRESS8K/text.txt");
    let error = read(fs.as_ref(), &volume, entry).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "the compressed data of an NTFS file compressed by Windows is missing"
    );
    // The renamed stream is now a stream like any other.
    let extended = fs.extended(&mut Cursor::new(&volume), entry.file).unwrap();
    assert_eq!(extended.streams().len(), 1);
    assert_eq!(extended.streams()[0].name, "XofCompressedData");
}

#[test]
fn unknown_algorithms_are_refused() {
    let original = volume();
    let mut volume = original.clone();
    let record = record_of(&volume, "small.txt");
    let point = find_attribute(&volume, record, REPARSE_POINT, "").unwrap();
    let value = point + record_le(&volume, record, point + 0x14, 2) as usize;
    assert_eq!(record_le(&volume, record, value + 20, 4), 3);
    patch(&mut volume, record, value + 20, &[9]);
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let entry = find(&entries, "XPRESS16K/small.txt");
    assert_eq!(
        entry.reparse.as_deref(),
        Some("Compressed by Windows (WOF)")
    );
    let error = read(fs.as_ref(), &volume, entry).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(error.to_string().contains("unknown algorithm"), "{error}");
    // XPRESS16K read as LZX: damaged.
    patch(&mut volume, record, value + 20, &[1]);
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let error = read(fs.as_ref(), &volume, find(&entries, "XPRESS16K/small.txt")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    /// Random byte flips in the compressed streams (chunk tables, Huffman
    /// tables, bit streams, stored chunks) never panic and never hang.
    #[test]
    fn damaged_wof_data_never_panics(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..40),
    ) {
        let mut volume = volume();
        let bytes: Vec<usize> = digests()
            .into_iter()
            .flat_map(|(path, _)| stored_ranges(&volume, path).into_iter().flatten())
            .collect();
        for (index, value) in flips {
            volume[*index.get(&bytes)] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Random byte flips in the file records of the WOF files (reparse
    /// points, sizes, the runs of both streams) never panic and never hang.
    #[test]
    fn damaged_wof_records_never_panic(
        records in prop::collection::vec(16_usize..48, 1..4),
        flips in prop::collection::vec((0_usize..1024, any::<u8>()), 1..24),
    ) {
        let mut volume = volume();
        let mft = super::tests::mft(&volume);
        for (index, (at, value)) in flips.into_iter().enumerate() {
            let record = records[index % records.len()];
            volume[mft + record * 1024 + at] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }
}

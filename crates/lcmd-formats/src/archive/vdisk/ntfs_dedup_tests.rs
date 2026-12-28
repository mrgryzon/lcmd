//! Files deduplicated by Windows Server: `ntfs-dedup-win.img` (the reparse
//! points and chunk store of three files of a volume Windows Server 2025
//! deduplicated, taken out by `dedup_win.py`), `ntfs-dedup.img` (made by
//! `ntfs_tree.py dedup` with `dedup_make.py` in the same layout: several data
//! containers, a compacted one, stored chunks), and the whole Windows sample
//! when `LCMD_DEDUP_SAMPLE` names it (an ignored test). Files read through
//! their stream maps from the chunk store, at any offset; damaged and missing
//! chunk stores, containers and chunks fail the files that use them and
//! nothing else.
#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;
use std::ops::Range;

use proptest::prelude::*;

use super::tests::{exercise, find, open, read, scan, sha256};
use super::*;
use crate::archive::vdisk::test_fixtures as fixtures;

const STORE: &str =
    "System Volume Information/Dedup/ChunkStore/{12345678-9ABC-DEF0-0123-456789ABCDEF}.ddp";
const NOTE: &str = "Deduplicated: data in the chunk store of the volume";

fn volume() -> Vec<u8> {
    fixtures::vdisk("ntfs-dedup.img")
}

/// The volume of files Windows Server 2025 deduplicated.
fn windows_volume() -> Vec<u8> {
    fixtures::vdisk("ntfs-dedup-win.img")
}

/// Its files and the SHA-256 Windows gave.
fn windows_digests() -> Vec<(&'static str, &'static str)> {
    include_str!("../../../tests/fixtures/vdisk/ntfs-dedup-win.sha256")
        .lines()
        .map(|line| line.split_once("  ").expect("digest  path"))
        .map(|(digest, path)| (path, digest))
        .collect()
}

const WINDOWS_STORE: &str =
    "System Volume Information/Dedup/ChunkStore/{52D8C8F5-64B4-4407-AA1B-1D9051291026}.ddp";

/// The deduplicated files of the fixture and the SHA-256 of the data
/// `dedup_make.py` stored.
fn digests() -> Vec<(&'static str, &'static str)> {
    include_str!("../../../tests/fixtures/vdisk/ntfs-dedup.sha256")
        .lines()
        .map(|line| line.split_once("  ").expect("digest  path"))
        .map(|(digest, path)| (path, digest))
        .collect()
}

fn ntfs(volume: &[u8]) -> NtfsFs {
    NtfsFs::open(&mut Cursor::new(volume), volume.len() as u64).unwrap()
}

/// The containers of the chunk store (paths in the volume).
fn containers(entries: &[VolumeEntry]) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| {
            (entry.path.starts_with(STORE) || entry.path.starts_with(WINDOWS_STORE))
                && entry.kind == VolumeEntryKind::File
        })
        .map(|entry| entry.path.clone())
        .collect()
}

/// Where the bytes of the file `path` lie in the volume, in order: `None`
/// for a hole (ntfs-3g leaves the zeros of the container headers sparse).
fn file_extents(volume: &[u8], path: &str) -> Vec<(Option<usize>, usize)> {
    let fs = ntfs(volume);
    let entries = scan(&fs, volume);
    let entry = find(&entries, path);
    let mut cursor = Cursor::new(volume);
    let mut reader = Volume::new(&mut cursor, fs.len, fs.geometry);
    match fs.layout(&mut reader, entry.file, None).unwrap().layout {
        Layout::Extents(extents) => extents
            .iter()
            .map(|extent| (extent.at.map(|at| at as usize), extent.len as usize))
            .collect(),
        // Small enough to lie in the file record.
        Layout::Resident(_) => Vec::new(),
        other => panic!("{path}: {other:?}"),
    }
}

/// The bytes of the file `path` that lie in the volume.
fn file_ranges(volume: &[u8], path: &str) -> Vec<Range<usize>> {
    file_extents(volume, path)
        .into_iter()
        .filter_map(|(at, len)| Some(at?..at? + len))
        .collect()
}

/// The offset in the volume of the byte at `offset` of the file `path`.
fn file_byte(volume: &[u8], path: &str, offset: usize) -> usize {
    let mut left = offset;
    for (at, len) in file_extents(volume, path) {
        if left < len {
            return at.expect("not in a hole") + left;
        }
        left -= len;
    }
    panic!("{path} has no byte {offset}");
}

/// A data chunk of a container: where its header starts, its stored
/// length and its compression (0 stored, 2 plain LZ77).
#[derive(Clone, Copy, Debug)]
struct Chunk {
    at: usize,
    stored: u32,
    compression: u32,
}

/// The bytes of the header of a data chunk.
const DATA_HEADER: usize = 0x58;

/// The data chunks of the container `path`.
fn chunks(volume: &[u8], path: &str) -> Vec<Chunk> {
    let fs = open(volume).unwrap();
    let entries = scan(fs.as_ref(), volume);
    let bytes = read(fs.as_ref(), volume, find(&entries, path)).unwrap();
    bytes
        .windows(0x24)
        .enumerate()
        .filter(|(_, window)| &window[..4] == b"Ckhr" && le16(window, 0x10) == 1)
        .map(|(at, window)| Chunk {
            at,
            stored: le32(window, 0x0C),
            compression: le32(window, 0x20),
        })
        .collect()
}

/// Replaces every UTF-16 `from` in the volume by `to` (as long): renames a
/// file or folder (its file name in its record and in its folder's index).
fn rename(volume: &mut [u8], from: &str, to: &str) {
    let encode =
        |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let (from, to) = (encode(from), encode(to));
    assert_eq!(from.len(), to.len());
    let mut renamed = 0;
    for at in 0..volume.len() - from.len() {
        if volume[at..at + from.len()] == from[..] {
            volume[at..at + to.len()].copy_from_slice(&to);
            renamed += 1;
        }
    }
    assert!(renamed > 0);
}

/// Reads every deduplicated file: its data or the error.
fn read_all(volume: &[u8]) -> Vec<(&'static str, io::Result<Vec<u8>>)> {
    let fs = open(volume).unwrap();
    let entries = scan(fs.as_ref(), volume);
    digests()
        .into_iter()
        .map(|(path, _)| (path, read(fs.as_ref(), volume, find(&entries, path))))
        .collect()
}

#[test]
fn deduplicated_files_read_like_their_data() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let digests = digests();
    assert_eq!(digests.len(), 5);
    for (path, digest) in digests {
        let entry = find(&entries, path);
        assert_eq!(entry.reparse.as_deref(), Some(NOTE), "{path}");
        let data = read(fs.as_ref(), &volume, entry).unwrap();
        assert_eq!(data.len() as u64, entry.size, "{path}");
        assert_eq!(sha256(&data), digest, "{path}");
    }
    let data = |path: &str| read(fs.as_ref(), &volume, find(&entries, path)).unwrap();
    assert!(data("big.txt").starts_with(b"dedup 0000: a deduplicated file\n"));
    assert_eq!(data("Shared/b.txt")[..150_000], data("Shared/a.txt")[..]);
    assert_eq!(data("plain.txt"), b"not deduplicated\n");
    // The chunk store is listed as it is: a data container per two chunks
    // and the one of moved.txt (compacted: generation 2), one stream
    // container.
    let containers = containers(&entries);
    assert!(containers.len() >= 4, "{containers:?}");
    assert!(containers.contains(&format!("{STORE}/Stream/00010000.00010000.ccc")));
    assert!(containers.contains(&format!("{STORE}/Data/00000005.00000002.ccc")));
    // Chunks are kept once: fewer than the files have.
    let stored: usize = containers
        .iter()
        .filter(|path| path.contains("/Data/"))
        .map(|path| chunks(&volume, path).len())
        .sum();
    assert!(stored < 4 + 4 + 5 + 2 + 1, "{stored}");
}

#[test]
fn deduplicated_files_read_at_any_offset() {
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
        let mut offsets = vec![0, 1, 39_999, 40_000, 65_536, 109_999, 110_000, 142_768];
        offsets.extend([size - 1, size, size + 10, 7, 200_000, 33_333, 12_345, 1]);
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

/// The chunk store is found by the first read when no scan found it.
#[test]
fn chunk_stores_are_found_without_a_scan() {
    let volume = volume();
    let entries = scan(&ntfs(&volume), &volume);
    let fs = ntfs(&volume);
    assert!(fs.stores.get().is_none());
    let entry = find(&entries, "big.txt");
    let data = read(&fs, &volume, entry).unwrap();
    assert_eq!(data.len(), 247_768);
    assert!(fs.stores.get().is_some());
}

#[test]
fn damaged_chunks_fail_only_their_files() {
    let original = volume();
    let fs = open(&original).unwrap();
    let entries = scan(fs.as_ref(), &original);
    // The stored chunk of big.txt (100000 bytes): a byte of its data.
    let (container, header) = containers(&entries)
        .into_iter()
        .find_map(|path| {
            let found = chunks(&original, &path)
                .into_iter()
                .find(|chunk| chunk.compression == 0 && chunk.stored == 100_000)?;
            Some((path, found.at))
        })
        .unwrap();
    let mut volume = original.clone();
    let at = file_byte(&volume, &container, header + DATA_HEADER + 100);
    volume[at] ^= 1;
    for (path, result) in read_all(&volume) {
        if path == "big.txt" {
            let error = result.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                error.to_string(),
                "a chunk of a deduplicated NTFS file does not match its hash"
            );
        } else {
            assert!(result.is_ok(), "{path}");
        }
    }
    // The first chunk of the shared text (compressed): every file that
    // shares it fails, the others read.
    let first = format!("{STORE}/Data/00000001.00000001.ccc");
    let chunk = chunks(&original, &first)[0];
    assert_eq!(chunk.compression, 2);
    let mut volume = original.clone();
    // Its stored bytes (the text compresses to a few hundred).
    for offset in 0..(chunk.stored as usize).min(64) {
        let at = file_byte(&volume, &first, chunk.at + DATA_HEADER + offset);
        volume[at] ^= 0x5A;
    }
    for (path, result) in read_all(&volume) {
        match path {
            "Shared/a.txt" | "Shared/b.txt" | "big.txt" => {
                let error = result.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{path}");
                assert!(error.to_string().contains("chunk"), "{path}: {error}");
            }
            _ => assert!(result.is_ok(), "{path}"),
        }
    }
}

#[test]
fn missing_containers_and_stores_fail_with_a_reason() {
    let original = volume();
    let error_of = |volume: &[u8], path: &str| {
        let fs = open(volume).unwrap();
        let entries = scan(fs.as_ref(), volume);
        read(fs.as_ref(), volume, find(&entries, path)).unwrap_err()
    };
    // The first data container renamed: the shared text fails, the other
    // files read.
    let mut volume = original.clone();
    rename(
        &mut volume,
        "00000001.00000001.ccc",
        "X0000001.00000001.ccc",
    );
    for (path, result) in read_all(&volume) {
        match path {
            "Shared/a.txt" | "Shared/b.txt" | "big.txt" => assert_eq!(
                result.unwrap_err().to_string(),
                "a container of the chunk store of a deduplicated NTFS file is missing",
                "{path}"
            ),
            _ => assert!(result.is_ok(), "{path}"),
        }
    }
    // The stream container renamed: every deduplicated file fails.
    let mut volume = original.clone();
    rename(
        &mut volume,
        "00010000.00010000.ccc",
        "00010000.0001000X.ccc",
    );
    for (path, result) in read_all(&volume) {
        assert_eq!(
            result.unwrap_err().to_string(),
            "a container of the chunk store of a deduplicated NTFS file is missing",
            "{path}"
        );
    }
    // The chunk store renamed: every deduplicated file fails, the listing
    // and other files do not.
    let mut volume = original.clone();
    rename(&mut volume, "{12345678-", "{X2345678-");
    let error = error_of(&volume, "moved.txt");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "the chunk store of a deduplicated NTFS file is missing"
    );
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    assert_eq!(
        read(fs.as_ref(), &volume, find(&entries, "plain.txt")).unwrap(),
        b"not deduplicated\n"
    );
}

/// A deduplicated file whose reparse point says another size (and no
/// longer matches its CRC-32) is damaged.
#[test]
fn size_mismatches_fail() {
    let original = volume();
    let fs = ntfs(&original);
    let entries = scan(&fs, &original);
    let entry = find(&entries, "noise.bin");
    let mut volume = original.clone();
    // The size (9000) is the fifth field of the record `FeRp`, 120 bytes
    // into it.
    let at = volume
        .windows(128)
        .position(|window| &window[..4] == b"FeRp" && le64(window, 120) == 9000)
        .unwrap();
    volume[at + 120..at + 128].copy_from_slice(&9001_u64.to_le_bytes());
    let fs = open(&volume).unwrap();
    let error = read(fs.as_ref(), &volume, entry).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the reparse point of a deduplicated NTFS file is damaged"
    );
}

/// The files Windows Server 2025 deduplicated read with the SHA-256 Windows
/// gave: their stream maps and chunks (plain LZ77) as Windows wrote them.
#[test]
fn windows_deduplicated_files_read_like_their_data() {
    let volume = windows_volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let digests = windows_digests();
    assert_eq!(digests.len(), 4);
    for (path, digest) in digests {
        let entry = find(&entries, path);
        if path != "tiny.txt" {
            assert_eq!(entry.reparse.as_deref(), Some(NOTE), "{path}");
        }
        let data = read(fs.as_ref(), &volume, entry).unwrap();
        assert_eq!(data.len() as u64, entry.size, "{path}");
        assert_eq!(sha256(&data), digest, "{path}");
    }
    let data = read(fs.as_ref(), &volume, find(&entries, "text1.txt")).unwrap();
    assert!(data.starts_with(b"dedup line 1 with some text\r\ndedup line 2 "));
    // One stream container, one data container (cut after the chunks of
    // these files).
    let containers = containers(&entries);
    assert_eq!(
        containers,
        [
            format!("{WINDOWS_STORE}/Data/00000001.00000001.ccc"),
            format!("{WINDOWS_STORE}/Stream/00010000.00010000.ccc"),
        ]
    );
    // 48 chunks, compressed with plain LZ77.
    let chunks = chunks(&volume, &containers[0]);
    assert_eq!(chunks.len(), 48);
    assert!(chunks.iter().all(|chunk| chunk.compression == 2));
}

#[test]
fn windows_deduplicated_files_read_at_any_offset() {
    let volume = windows_volume();
    let fs = ntfs(&volume);
    let entries = scan(&fs, &volume);
    let entry = find(&entries, "text3-extended.txt");
    let whole = read(&fs, &volume, entry).unwrap();
    let mut reader = fs
        .open_data(Box::new(Cursor::new(volume.clone())), entry.file, None)
        .unwrap()
        .0;
    let size = entry.size;
    for offset in [
        size - 1,
        0,
        4_000_000,
        63_397,
        63_398,
        1,
        2_500_000,
        size,
        size + 5,
    ] {
        assert_eq!(reader.seek(SeekFrom::Start(offset)).unwrap(), offset);
        let mut read = Vec::new();
        reader
            .by_ref()
            .take(200_000)
            .read_to_end(&mut read)
            .unwrap();
        let from = (offset as usize).min(whole.len());
        let to = (from + 200_000).min(whole.len());
        assert!(read == whole[from..to], "at {offset}");
    }
}

/// The chunks of the files Windows deduplicated are checked: a changed byte
/// in one fails the files that share it.
#[test]
fn windows_damaged_chunks_fail_their_files() {
    let original = windows_volume();
    let fs = open(&original).unwrap();
    let entries = scan(fs.as_ref(), &original);
    let data = format!("{WINDOWS_STORE}/Data/00000001.00000001.ccc");
    // The last chunk: only text3-extended.txt has it.
    let last = *chunks(&original, &data).last().unwrap();
    let mut volume = original.clone();
    let at = file_byte(&volume, &data, last.at + DATA_HEADER + 40);
    volume[at] ^= 0x10;
    for (path, _) in windows_digests() {
        let result = read(fs.as_ref(), &volume, find(&entries, path));
        if path == "text3-extended.txt" {
            let error = result.unwrap_err();
            assert!(error.to_string().contains("chunk"), "{error}");
        } else {
            assert!(result.is_ok(), "{path}");
        }
    }
}

/// Every file of the volume Windows Server 2025 deduplicated,
/// before and after its garbage collection, reads with the SHA-256 Windows
/// gave. The sample is a folder with `partition.ntfs` (the NTFS partition
/// of `dedup.vhdx`: `qemu-img convert -O raw`, then `7z e`) and
/// `hashes-dedup.txt`: `LCMD_DEDUP_SAMPLE` names it, else `target/
/// dedup-sample` of the checkout (which the test container sees); see the
/// fixtures README.
#[test]
#[ignore = "needs the Windows sample (target/dedup-sample)"]
fn windows_sample_reads_like_its_data() {
    let sample = std::env::var_os("LCMD_DEDUP_SAMPLE").map_or_else(
        || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dedup-sample"),
        std::path::PathBuf::from,
    );
    // `--ignored --filter vdisk` runs this in every checkout: without the
    // sample there is nothing to check (the dedup fixtures cover the parser).
    if !sample.join("partition.ntfs").exists() {
        eprintln!("skipped: no Windows sample in {}", sample.display());
        return;
    }
    let partition = sample.join("partition.ntfs");
    let len = std::fs::metadata(&partition).unwrap().len();
    let file = || std::fs::File::open(&partition).unwrap();
    let fs = NtfsDriver.open(&mut file(), len).unwrap();
    let mut entries = Vec::new();
    fs.scan(
        &mut file(),
        ScanLimits {
            max_entries: 10_000,
            max_depth: 32,
        },
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )
    .unwrap();
    let hashes = std::fs::read_to_string(sample.join("hashes-dedup.txt")).unwrap();
    let mut checked = 0;
    for line in hashes.lines() {
        let Some((digest, name)) = line.trim().split_once("  ") else {
            continue;
        };
        let Some(entry) = entries.iter().find(|entry| entry.path == name) else {
            // Deleted before the garbage collection.
            assert_eq!(name, "todelete.exe");
            continue;
        };
        let mut data = Vec::new();
        fs.open_file(Box::new(file()), entry.file, entry.size)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(sha256(&data), digest.to_ascii_lowercase(), "{name}");
        checked += 1;
    }
    assert_eq!(checked, 9);
}

/// NTFS volumes, deduplicated ones too, are read-only.
#[test]
fn writes_are_refused() {
    assert!(!NtfsDriver.writable());
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    /// Random byte flips in the containers (headers, redirection tables,
    /// chunk headers, compressed and stored chunks, the stream maps) never
    /// panic, and what reads is the data: every chunk is checked against
    /// its hash.
    #[test]
    fn damaged_chunk_stores_read_the_data_or_fail(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..24),
    ) {
        static BYTES: std::sync::OnceLock<(Vec<u8>, Vec<usize>)> = std::sync::OnceLock::new();
        let (original, bytes) = BYTES.get_or_init(|| {
            let volume = volume();
            let entries = scan(&ntfs(&volume), &volume);
            let bytes = containers(&entries)
                .iter()
                .flat_map(|path| file_ranges(&volume, path).into_iter().flatten())
                .collect();
            (volume, bytes)
        });
        let mut volume = original.clone();
        for (index, value) in flips {
            volume[*index.get(bytes)] ^= value | 1;
        }
        let digests = digests();
        for (path, result) in read_all(&volume) {
            if let Ok(data) = result {
                let digest = digests.iter().find(|(name, _)| *name == path).unwrap().1;
                prop_assert_eq!(sha256(&data), digest);
            }
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Random byte flips in the containers Windows wrote never panic, and
    /// what reads is the data.
    #[test]
    fn damaged_windows_chunk_stores_read_the_data_or_fail(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..16),
    ) {
        static BYTES: std::sync::OnceLock<(Vec<u8>, Vec<usize>)> = std::sync::OnceLock::new();
        let (original, bytes) = BYTES.get_or_init(|| {
            let volume = windows_volume();
            let entries = scan(&ntfs(&volume), &volume);
            let bytes = containers(&entries)
                .iter()
                .flat_map(|path| file_ranges(&volume, path).into_iter().flatten())
                .collect();
            (volume, bytes)
        });
        let mut volume = original.clone();
        for (index, value) in flips {
            volume[*index.get(bytes)] ^= value | 1;
        }
        let fs = open(&volume).unwrap();
        let entries = scan(fs.as_ref(), &volume);
        for (path, digest) in windows_digests() {
            if let Ok(data) = read(fs.as_ref(), &volume, find(&entries, path)) {
                prop_assert_eq!(sha256(&data), digest);
            }
        }
    }

    /// Random byte flips in the file records (reparse points, sizes, the
    /// names of the chunk store) never panic and never hang.
    #[test]
    fn damaged_dedup_records_never_panic(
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

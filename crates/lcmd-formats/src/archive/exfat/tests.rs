#![allow(clippy::cast_possible_truncation)]

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::test_builder as builder;
use super::*;

use builder::{Built, DEFAULT_MTIME, ExFatBuilder, Time};

fn open(bytes: &[u8]) -> Result<ExFatVolume, ExFatError> {
    ExFatVolume::open(&mut Cursor::new(bytes), Region::whole(bytes.len() as u64))
}

type Scanned = (VolumeInfo, BTreeMap<String, ExFatEntry>);

fn scan_with(bytes: &[u8], limits: Limits) -> Result<Scanned, ExFatError> {
    let volume = open(bytes)?;
    let mut entries = BTreeMap::new();
    let info = volume.scan(
        &mut Cursor::new(bytes),
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.insert(entry.path.clone(), entry);
            Ok::<(), ExFatError>(())
        },
    )?;
    Ok((info, entries))
}

fn scan_all(bytes: &[u8]) -> Result<Scanned, ExFatError> {
    scan_with(bytes, Limits::default())
}

fn error_of(bytes: &[u8]) -> String {
    match scan_all(bytes) {
        Ok((_, entries)) => panic!("scanned {:?}", entries.keys().collect::<Vec<_>>()),
        Err(error) => error.to_string(),
    }
}

fn read_file(bytes: &[u8], entry: &ExFatEntry) -> io::Result<Vec<u8>> {
    let volume = open(bytes).map_err(|error| io::Error::other(error.to_string()))?;
    let mut out = Vec::new();
    volume
        .file_reader(Cursor::new(bytes), entry.data, entry.size)
        .read_to_end(&mut out)?;
    Ok(out)
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 13 % 251) as u8).collect()
}

const LONG_NAME: &str = "A rather long Ünïcödé file name with emoji 😀 and more than fifteen characters, \
     spread over several name entries.txt";
const DEEP: &str = "d1/d2/d3/d4/d5/d6/d7/d8/d9/d10/deep.txt";

fn sample() -> ExFatBuilder {
    ExFatBuilder::new()
        .label("My SD card")
        .file("README.TXT", b"hello exFAT\n")
        .file("Docs/Chained.bin", &pattern(10_000))
        .file("Docs/Fragmented.bin", &pattern(30_000))
        .fragmented("Docs/Fragmented.bin")
        .file("Contiguous.bin", &pattern(20_000))
        .no_fat_chain("Contiguous.bin")
        .file("Partial.bin", &pattern(9_000))
        .valid_length("Partial.bin", 5_000)
        .file("Partial contiguous.bin", &pattern(9_000))
        .valid_length("Partial contiguous.bin", 4_097)
        .no_fat_chain("Partial contiguous.bin")
        .file(&format!("Docs/{LONG_NAME}"), b"long")
        .file(DEEP, b"deep")
        .file("Empty.txt", b"")
        .dir("Empty folder")
        .dir("Contiguous folder")
        .no_fat_chain("Contiguous folder")
        .file("Contiguous folder/inside.txt", b"inside")
        .file("Hidden.sys", b"h")
        .attributes(
            "Hidden.sys",
            builder::ATTR_HIDDEN | builder::ATTR_SYSTEM | builder::ATTR_READ_ONLY,
        )
        .modified(
            "README.TXT",
            Time {
                timestamp: builder::timestamp(2024, 6, 1, 12, 30, 10),
                ten_ms: 150,
                utc_offset: builder::utc_offset(120),
            },
        )
}

#[test]
fn sample_volume_lists_and_reads_everything() {
    let built = sample().build();
    let bytes = &built.bytes;
    let (info, entries) = scan_all(bytes).unwrap();
    assert_eq!(info.label.as_deref(), Some("My SD card"));
    assert!(!info.dirty);
    assert_eq!(info.bitmaps.len(), 1);
    assert!(info.upcase_table.is_some());
    let mut paths: Vec<&str> = entries.keys().map(String::as_str).collect();
    paths.sort_unstable();
    let long = format!("Docs/{LONG_NAME}");
    for expected in [
        "README.TXT",
        "Docs",
        "Docs/Chained.bin",
        "Docs/Fragmented.bin",
        long.as_str(),
        "Contiguous.bin",
        "Partial.bin",
        "Empty.txt",
        "Empty folder",
        "Contiguous folder/inside.txt",
        "d1/d2/d3",
        DEEP,
        "Hidden.sys",
    ] {
        assert!(entries.contains_key(expected), "{expected} in {paths:?}");
    }
    let file = |path: &str| read_file(bytes, &entries[path]).unwrap();
    assert_eq!(file("README.TXT"), b"hello exFAT\n");
    assert_eq!(file("Docs/Chained.bin"), pattern(10_000));
    assert_eq!(file("Docs/Fragmented.bin"), pattern(30_000));
    assert_eq!(file("Contiguous.bin"), pattern(20_000));
    assert_eq!(file(&long), b"long");
    assert_eq!(file(DEEP), b"deep");
    assert_eq!(file("Empty.txt"), b"");
    assert_eq!(file("Contiguous folder/inside.txt"), b"inside");
    for (path, valid) in [("Partial.bin", 5_000), ("Partial contiguous.bin", 4_097)] {
        let mut expected = pattern(9_000);
        expected[valid..].fill(0);
        assert_eq!(file(path), expected, "{path}");
        assert_eq!(entries[path].size, 9_000);
    }
    assert!(entries["Contiguous.bin"].data.contiguous);
    assert!(!entries["Docs/Chained.bin"].data.contiguous);
    // The fragmented file really is fragmented.
    let chain = &built.chains["Docs/Fragmented.bin"];
    assert!(chain.windows(2).all(|pair| pair[1] != pair[0] + 1));
    let docs = &entries["Docs"];
    assert!(docs.is_dir);
    assert_eq!(docs.size, 0);
    assert_eq!(docs.attributes, ATTR_DIRECTORY);
    assert_eq!(
        entries["Hidden.sys"].attributes,
        ATTR_HIDDEN | ATTR_SYSTEM | ATTR_READ_ONLY | ATTR_ARCHIVE
    );
    assert_eq!(
        entries["Docs/Chained.bin"].modified,
        Some(UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME as u64))
    );
    // 12:30:10.00 + 1.50 s at UTC+2 is 10:30:11.50 UTC.
    let readme = UNIX_EPOCH + Duration::from_millis(1_717_237_811_500);
    assert_eq!(entries["README.TXT"].modified, Some(readme));
}

#[test]
fn times_without_a_valid_offset_are_local_and_negative_offsets_work() {
    let time = |utc_offset| {
        let built = ExFatBuilder::new()
            .file("a", b"a")
            .modified(
                "a",
                Time {
                    timestamp: builder::DEFAULT_TIMESTAMP,
                    ten_ms: 0,
                    utc_offset,
                },
            )
            .build();
        scan_all(&built.bytes).unwrap().1["a"].modified.unwrap()
    };
    let utc = UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME as u64);
    // No local offset is installed in the tests: local time is UTC.
    assert_eq!(time(0), utc);
    // UTC-5:30: the wall clock is behind UTC.
    assert_eq!(
        time(builder::utc_offset(-330)),
        utc + Duration::from_mins(330)
    );
}

/// The up-case table's directory entry (offset in the image).
fn upcase_entry(built: &Built) -> usize {
    let root = built.cluster_offset(built.root_cluster);
    (0..16)
        .map(|slot| root + slot * 32)
        .find(|&at| built.bytes[at] == TYPE_UPCASE)
        .unwrap()
}

fn upcase_of(bytes: &[u8]) -> Upcase {
    let (info, _) = scan_all(bytes).unwrap();
    open(bytes).unwrap().upcase(&mut Cursor::new(bytes), &info)
}

#[test]
fn the_up_case_table_is_read_or_replaced_by_the_standard_one() {
    // The builder writes the standard table, read as it is.
    let built = sample().build();
    assert_eq!(upcase_of(&built.bytes), Upcase::standard());
    let entry = upcase_entry(&built);
    let first = u32::from_le_bytes(built.bytes[entry + 20..entry + 24].try_into().unwrap());
    let table = built.cluster_offset(first);
    // A table of the volume's own ('a' upper-cased to 'X'), checksum fixed.
    let mut own = built.bytes.clone();
    own[table + 0xC2] = b'X';
    let len = usize::try_from(u64::from_le_bytes(
        own[entry + 24..entry + 32].try_into().unwrap(),
    ))
    .unwrap();
    let mut table_bytes = Vec::new();
    // The table may span several clusters: read it through the reader.
    let (info, _) = scan_all(&own).unwrap();
    open(&own)
        .unwrap()
        .file_reader(
            Cursor::new(&own),
            DataRef {
                first_cluster: first,
                contiguous: false,
                valid: len as u64,
            },
            len as u64,
        )
        .read_to_end(&mut table_bytes)
        .unwrap();
    let checksum = upcase::table_checksum(&table_bytes);
    // (Primary entries without secondaries have no set checksum.)
    own[entry + 4..entry + 8].copy_from_slice(&checksum.to_le_bytes());
    let upcase = upcase_of(&own);
    assert_eq!(upcase.upper(u16::from(b'a')), u16::from(b'X'));
    assert!(info.upcase_table.is_some());
    // A wrong checksum, a length past a whole table or odd, a cluster
    // outside the heap, no entry: the standard table.
    let cases: [(usize, Vec<u8>); 5] = [
        (entry + 4, vec![0xFF]),
        (
            entry + 24,
            (upcase::MAX_TABLE_BYTES + 2).to_le_bytes().to_vec(),
        ),
        (entry + 24, 5_u64.to_le_bytes().to_vec()),
        (entry + 20, u32::MAX.to_le_bytes().to_vec()),
        (entry, vec![0x02]),
    ];
    for (at, patch) in cases {
        let mut bytes = own.clone();
        bytes[at..at + patch.len()].copy_from_slice(&patch);
        assert_eq!(upcase_of(&bytes), Upcase::standard(), "patch at {at}");
    }
}

#[test]
fn texfat_volumes_use_the_active_fat() {
    let built = ExFatBuilder::new()
        .texfat()
        .stale_inactive()
        .file("f.bin", &pattern(20_000))
        .fragmented("f.bin")
        .build();
    let volume = open(&built.bytes).unwrap();
    assert_eq!(volume.geometry.fat_count, 2);
    assert_eq!(volume.geometry.active_fat, 1);
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(
        read_file(&built.bytes, &entries["f.bin"]).unwrap(),
        pattern(20_000)
    );
}

#[test]
fn dirty_volumes_are_read_and_say_so() {
    let built = ExFatBuilder::new().dirty().file("a", b"a").build();
    let (info, entries) = scan_all(&built.bytes).unwrap();
    assert!(info.dirty);
    assert!(entries.contains_key("a"));
}

#[test]
fn a_damaged_boot_region_falls_back_to_the_backup() {
    let mut built = sample().build();
    built.bytes[100] ^= 0xFF;
    let volume = open(&built.bytes).unwrap();
    assert!(volume.geometry.from_backup);
    assert!(scan_all(&built.bytes).unwrap().1.contains_key("README.TXT"));
    // The main boot sector gone entirely, with 4 KiB sectors.
    let mut built = ExFatBuilder::new()
        .sector_shift(12)
        .cluster_shift(0)
        .size(2 << 20)
        .file("a", b"a")
        .build();
    built.bytes[..512].fill(0);
    assert!(open(&built.bytes).unwrap().geometry.from_backup);
    // Both damaged: the reason of the main one.
    let mut built = sample().build();
    built.bytes[100] ^= 0xFF;
    let backup = 12 * built.sector_bytes;
    built.bytes[backup + 100] ^= 0xFF;
    assert_eq!(
        open(&built.bytes).unwrap_err().to_string(),
        "the exFAT boot region checksum does not match"
    );
}

#[test]
fn the_flags_and_percent_in_use_are_outside_the_checksum() {
    let mut built = sample().build();
    built.bytes[106] |= FLAG_VOLUME_DIRTY as u8;
    built.bytes[112] = 42;
    let volume = open(&built.bytes).unwrap();
    assert!(!volume.geometry.from_backup);
    assert!(volume.geometry.dirty());
}

#[test]
fn bad_boot_sectors_say_why() {
    let cases: [(usize, &[u8], &str); 7] = [
        (108, &[8], "bad exFAT sector size"),
        (109, &[20], "bad exFAT cluster size"),
        (105, &[2], "unsupported exFAT version"),
        (110, &[3], "bad exFAT FAT count"),
        (92, &[0, 0, 0, 0], "bad exFAT cluster count"),
        (
            96,
            &[0xFF, 0xFF, 0, 0],
            "the exFAT root folder lies outside the cluster heap",
        ),
        (88, &[1, 0, 0, 0], "the exFAT FAT overlaps the cluster heap"),
    ];
    for (at, value, reason) in cases {
        let mut built = sample().build();
        for region in 0..2 {
            let start = region * 12 * built.sector_bytes;
            built.bytes[start + at..start + at + value.len()].copy_from_slice(value);
            built.fix_boot_checksum(region);
        }
        assert_eq!(open(&built.bytes).unwrap_err().to_string(), reason, "{at}");
    }
    // Active FAT 1 of one.
    let mut built = sample().build();
    for region in 0..2 {
        built.bytes[region * 12 * built.sector_bytes + 106] |= 1;
    }
    assert_eq!(
        open(&built.bytes).unwrap_err().to_string(),
        "the active exFAT FAT does not exist"
    );
    // A truncated image.
    let built = sample().build();
    let cut = &built.bytes[..built.bytes.len() / 2];
    assert_eq!(
        open(cut).unwrap_err().to_string(),
        "the exFAT volume is larger than its partition"
    );
}

#[test]
fn probe_needs_a_real_boot_sector() {
    let built = sample().build();
    let len = built.bytes.len() as u64;
    assert!(probe(&built.bytes[..1024], len));
    assert!(!probe(&built.bytes[..1024], len / 2));
    let mut head = built.bytes[..1024].to_vec();
    head[20] = 1;
    assert!(!probe(&head, len));
    assert!(!probe(&[0; 1024], len));
    assert!(!probe(&built.bytes[..100], len));
}

/// Replaces the end marker and the free entries after it in the folder `path`
/// with unused entries, so the folder is read to the end of its chain.
fn without_end_marker(built: &mut Built, path: &str) {
    for cluster in built.chains[path].clone() {
        let start = built.cluster_offset(cluster);
        for at in (start..start + built.cluster_bytes).step_by(32) {
            if built.bytes[at] == 0 {
                built.bytes[at] = 0x01;
            }
        }
    }
}

/// Changes the entry set of `path` with `change` and fixes its checksum.
fn with_set(path: &str, change: impl Fn(&mut [u8])) -> Vec<u8> {
    let mut built = sample().build();
    let (at, len) = built.set_range(path);
    change(&mut built.bytes[at..at + len]);
    built.fix_set_checksum(path);
    built.bytes
}

#[test]
fn damaged_entry_sets_say_why() {
    let mut built = sample().build();
    let (at, _) = built.set_range("README.TXT");
    built.bytes[at + 70] ^= 1;
    assert_eq!(
        error_of(&built.bytes),
        "exFAT directory entry set checksum mismatch"
    );
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (
            with_set("README.TXT", |set| set[32 + 3] = 40),
            "bad exFAT file name length",
        ),
        (
            with_set("README.TXT", |set| set[32 + 3] = 0),
            "bad exFAT file name length",
        ),
        (
            with_set("README.TXT", |set| set[32] = 0xC1),
            "exFAT file entry without a stream extension",
        ),
        (
            with_set("README.TXT", |set| set[64] = 0xC2),
            "missing exFAT file name entry",
        ),
        (
            with_set("README.TXT", |set| set[32 + 8] = 0xFF),
            "exFAT valid data length exceeds the file size",
        ),
        (
            with_set("README.TXT", |set| {
                set[32 + 24..32 + 32].copy_from_slice(&u64::MAX.to_le_bytes());
                set[32 + 8..32 + 16].copy_from_slice(&0_u64.to_le_bytes());
            }),
            "exFAT file is larger than the volume",
        ),
        (
            with_set("README.TXT", |set| {
                set[32 + 20..32 + 24].copy_from_slice(&u32::MAX.to_le_bytes());
            }),
            "exFAT file lies outside the cluster heap",
        ),
        (
            with_set("Contiguous.bin", |set| {
                let last = 2_u32 + (1 << 30);
                set[32 + 20..32 + 24].copy_from_slice(&last.to_le_bytes());
            }),
            "exFAT file lies outside the cluster heap",
        ),
        (
            with_set("README.TXT", |set| set[32 + 1] = 0),
            "exFAT file without clusters",
        ),
        (
            with_set("README.TXT", |set| {
                set[66..68].copy_from_slice(&u16::from(b'/').to_le_bytes());
            }),
            "unsafe name in exFAT volume",
        ),
    ];
    for (bytes, reason) in cases {
        assert_eq!(error_of(&bytes), reason);
    }
    // A folder whose chain is shorter than its size.
    let mut built = sample().build();
    without_end_marker(&mut built, "Docs");
    let (at, _) = built.set_range("Docs");
    built.bytes[at + 56..at + 64].copy_from_slice(&(64 * 1024_u64).to_le_bytes());
    built.fix_set_checksum("Docs");
    assert_eq!(error_of(&built.bytes), "exFAT folder chain ends early");
    // Too many secondary entries (checked before the set is read).
    let bytes = with_set("README.TXT", |set| set[1] = MAX_SECONDARY + 1);
    assert_eq!(error_of(&bytes), "bad exFAT secondary entry count");
    // A set cut short by a deleted entry.
    let mut built = sample().build();
    let (at, _) = built.set_range("README.TXT");
    built.bytes[at + 64] &= 0x7F;
    assert_eq!(
        error_of(&built.bytes),
        "incomplete exFAT directory entry set"
    );
}

#[test]
fn unpaired_surrogates_become_replacement_characters() {
    let bytes = with_set("README.TXT", |set| {
        set[66..68].copy_from_slice(&0xD800_u16.to_le_bytes());
    });
    let (_, entries) = scan_all(&bytes).unwrap();
    assert!(
        entries.contains_key("\u{FFFD}EADME.TXT"),
        "{:?}",
        entries.keys()
    );
    assert_eq!(decode_name(&[0x61, 0xDC00, 0x62]), "a\u{FFFD}b");
    assert_eq!(decode_name(&[0xD83D, 0xDE00]), "😀");
}

#[test]
fn deleted_and_unknown_benign_entries_are_skipped() {
    let mut built = sample().build();
    let (at, len) = built.set_range("README.TXT");
    for entry in (at..at + len).step_by(32) {
        built.bytes[entry] &= 0x7F;
    }
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(!entries.contains_key("README.TXT"));
    assert!(entries.contains_key("Empty.txt"));
}

#[test]
fn chains_that_loop_or_break_fail() {
    // A folder chain that loops.
    let mut built = sample().build();
    without_end_marker(&mut built, "");
    assert!(scan_all(&built.bytes).is_ok());
    let root = built.root_cluster;
    built.set_fat(root, root);
    assert_eq!(error_of(&built.bytes), "exFAT folder loop");
    // A bad cluster in the root folder chain.
    let mut built = sample().build();
    without_end_marker(&mut built, "");
    built.set_fat(root, 0xFFFF_FFF7);
    assert_eq!(error_of(&built.bytes), "bad cluster in an exFAT chain");
    // File chains: loops, free clusters, early ends.
    for (value, kind) in [
        (None, io::ErrorKind::InvalidData),
        (Some(0), io::ErrorKind::InvalidData),
        (Some(0xFFFF_FFFF), io::ErrorKind::InvalidData),
        (Some(0x00FF_FFFF), io::ErrorKind::InvalidData),
    ] {
        let mut built = sample().build();
        let chain = built.chains["Docs/Fragmented.bin"].clone();
        built.set_fat(chain[2], value.unwrap_or(chain[0]));
        let (_, entries) = scan_all(&built.bytes).unwrap();
        let error = read_file(&built.bytes, &entries["Docs/Fragmented.bin"]).unwrap_err();
        assert_eq!(error.kind(), kind, "{value:?}: {error}");
    }
}

#[test]
fn shared_folder_clusters_fail() {
    let mut built = sample().build();
    let docs = built.chains["Docs"][0];
    let (at, _) = built.set_range("Empty folder");
    built.bytes[at + 52..at + 56].copy_from_slice(&docs.to_le_bytes());
    built.fix_set_checksum("Empty folder");
    assert_eq!(error_of(&built.bytes), "exFAT folder loop");
}

#[test]
fn limits_bound_the_scan() {
    let bytes = sample().build().bytes;
    let shallow = Limits {
        max_records: 1_000,
        max_depth: 3,
    };
    assert_eq!(
        scan_with(&bytes, shallow).unwrap_err().to_string(),
        "disk image folder nesting limit exceeded"
    );
    let few = Limits {
        max_records: 10,
        max_depth: MAX_DEPTH,
    };
    assert_eq!(
        scan_with(&bytes, few).unwrap_err().to_string(),
        "archive entry limit exceeded"
    );
    let volume = open(&bytes).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = volume.scan(
        &mut Cursor::new(&bytes),
        Limits::default(),
        &cancel,
        &mut |_| Ok::<(), ExFatError>(()),
    );
    assert!(matches!(result, Err(ExFatError::Cancelled)));
}

#[test]
fn large_clusters_and_sectors() {
    for (sector_shift, cluster_shift) in [(9, 0), (12, 0), (12, 4), (9, 7)] {
        let built = ExFatBuilder::new()
            .sector_shift(sector_shift)
            .cluster_shift(cluster_shift)
            .size(4 << 20)
            .file("a/b.bin", &pattern(100_000))
            .fragmented("a/b.bin")
            .build();
        let (_, entries) = scan_all(&built.bytes).unwrap();
        assert_eq!(
            read_file(&built.bytes, &entries["a/b.bin"]).unwrap(),
            pattern(100_000),
            "{sector_shift} {cluster_shift}"
        );
    }
}

#[test]
fn volumes_inside_a_larger_image() {
    let built = sample().build();
    let mut image = vec![0xAA_u8; 3 * 512];
    image.extend_from_slice(&built.bytes);
    image.extend_from_slice(&[0x55; 1024]);
    let region = Region {
        offset: 3 * 512,
        len: built.bytes.len() as u64,
    };
    let volume = ExFatVolume::open(&mut Cursor::new(&image), region).unwrap();
    let mut found = Vec::new();
    volume
        .scan(
            &mut Cursor::new(&image),
            Limits::default(),
            &CancelToken::default(),
            &mut |entry| {
                found.push(entry);
                Ok::<(), ExFatError>(())
            },
        )
        .unwrap();
    let entry = found
        .iter()
        .find(|entry| entry.path == "Docs/Fragmented.bin")
        .unwrap();
    let mut out = Vec::new();
    volume
        .file_reader(Cursor::new(&image), entry.data, entry.size)
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, pattern(30_000));
}

#[test]
fn visited_runs_merge_and_detect_overlaps() {
    let mut visited = Visited::new();
    assert!(visited.insert_run(10, 5));
    assert!(!visited.insert_run(14, 1));
    assert!(!visited.insert_run(5, 6));
    assert!(visited.insert_run(5, 5));
    assert!(visited.insert_run(15, 1));
    assert_eq!(visited.runs.len(), 1, "{:?}", visited.runs);
    assert!(visited.insert(u32::MAX));
    assert!(!visited.insert(u32::MAX));
    assert!(!visited.insert_run(u32::MAX, 2));
    assert!(visited.insert_run(3, 0));
}

/// Counts the bytes read.
struct Counting<R> {
    inner: R,
    read: u64,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count as u64;
        Ok(count)
    }
}

impl<R: Seek> Seek for Counting<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.inner.seek(from)
    }
}

/// FAT blocks a chain may look up (one per cluster, at most).
fn lookups_bound(volume: &ExFatVolume) -> u64 {
    u64::from(volume.geometry.clusters)
}

/// Scans `bytes` and reads every file and the up-case table: no panic,
/// bounded reads, checked sizes.
fn check_bounded(bytes: &[u8]) {
    let Ok(volume) = open(bytes) else {
        return;
    };
    let mut reader = Counting {
        inner: Cursor::new(bytes),
        read: 0,
    };
    let mut entries = Vec::new();
    let limits = Limits {
        max_records: 100_000,
        max_depth: MAX_DEPTH,
    };
    let scanned = volume.scan(&mut reader, limits, &CancelToken::default(), &mut |entry| {
        for name in entry.path.split('/') {
            assert!(is_safe_name(name), "{:?}", entry.path);
        }
        assert!(entry.size <= volume.geometry.heap_bytes());
        entries.push(entry);
        Ok::<(), ExFatError>(())
    });
    // The up-case table: at most a whole table read, whatever the entry says.
    if let Ok(info) = &scanned {
        let mut reader = Counting {
            inner: Cursor::new(bytes),
            read: 0,
        };
        let _ = volume.upcase(&mut reader, info);
        assert!(reader.read <= upcase::MAX_TABLE_BYTES + (lookups_bound(&volume) + 2) * FAT_BLOCK);
    }
    let size = bytes.len() as u64;
    let lookups = u64::from(volume.geometry.clusters) + 2;
    assert!(
        reader.read <= size + lookups * FAT_BLOCK,
        "read {} of {size}",
        reader.read
    );
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        let mut out = Vec::new();
        let mut file = volume.file_reader(Cursor::new(bytes), entry.data, entry.size);
        if file.read_to_end(&mut out).is_ok() {
            assert_eq!(out.len() as u64, entry.size);
        }
        assert!(out.len() as u64 <= entry.size);
    }
}

fn fixtures() -> Vec<Built> {
    vec![
        sample().build(),
        ExFatBuilder::new()
            .texfat()
            .sector_shift(12)
            .cluster_shift(0)
            .size(2 << 20)
            .file("x/y/z.bin", &pattern(9_000))
            .fragmented("x/y/z.bin")
            .build(),
    ]
}

/// Byte ranges worth corrupting: the boot sector, the FAT, every folder
/// cluster.
fn metadata_ranges(built: &Built) -> Vec<(usize, usize)> {
    let fat = built.fats[built.active];
    let mut ranges = vec![(0, 512), (fat, built.fat_bytes.min(4096))];
    for (path, chain) in &built.chains {
        let is_dir = path.is_empty()
            || built.entries.get(path).is_some_and(|&at| {
                u16::from_le_bytes([built.bytes[at + 4], built.bytes[at + 5]]) & ATTR_DIRECTORY != 0
            });
        if is_dir {
            for cluster in chain {
                ranges.push((built.cluster_offset(*cluster), built.cluster_bytes));
            }
        }
    }
    ranges
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn corrupted_metadata_never_panics(
        index in 0_usize..2,
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        fix in any::<bool>(),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let fixtures = fixtures();
        let mut built = fixtures[index].clone();
        let ranges = metadata_ranges(&built);
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            built.bytes[start + at.index(len)] = value;
        }
        if fix {
            // Get past the checksums to reach the checks behind them.
            built.fix_boot_checksum(0);
            let paths: Vec<String> = built.entries.keys().cloned().collect();
            for path in paths {
                let at = built.entries[&path];
                if built.bytes[at] == TYPE_FILE
                    && (MIN_SECONDARY..=MAX_SECONDARY).contains(&built.bytes[at + 1])
                    && at + (usize::from(built.bytes[at + 1]) + 1) * 32 <= built.bytes.len()
                {
                    built.fix_set_checksum(&path);
                }
            }
        }
        if let Some(cut) = cut {
            built.bytes.truncate(cut.index(built.bytes.len()));
        }
        check_bounded(&built.bytes);
    }

    #[test]
    fn corrupted_entry_fields_never_panic(
        path in 0_usize..64,
        edits in prop::collection::vec((0_usize..96, any::<u8>()), 1..8),
    ) {
        let mut built = sample().build();
        let paths: Vec<String> = built.entries.keys().cloned().collect();
        let path = &paths[path % paths.len()];
        let at = built.entries[path];
        for (offset, value) in edits {
            // Not the type and count of the File entry: the set must stay a set.
            if offset >= 2 {
                built.bytes[at + offset] = value;
            }
        }
        built.fix_set_checksum(path);
        check_bounded(&built.bytes);
    }

    #[test]
    fn random_boot_sectors_never_panic(
        sector_shift in 7_u8..14,
        cluster_shift in 0_u8..20,
        fats in 0_u8..4,
        fat_offset in 0_u32..64,
        fat_length in 0_u32..64,
        heap_offset in 0_u32..128,
        clusters in 0_u32..10_000,
        root in 0_u32..64,
        body in prop::collection::vec(any::<u8>(), 0..65_536),
    ) {
        let mut bytes = vec![0_u8; 512];
        bytes[3..11].copy_from_slice(SIGNATURE);
        bytes[80..84].copy_from_slice(&fat_offset.to_le_bytes());
        bytes[84..88].copy_from_slice(&fat_length.to_le_bytes());
        bytes[88..92].copy_from_slice(&heap_offset.to_le_bytes());
        bytes[92..96].copy_from_slice(&clusters.to_le_bytes());
        bytes[96..100].copy_from_slice(&root.to_le_bytes());
        bytes[104..106].copy_from_slice(&0x0100_u16.to_le_bytes());
        bytes[108] = sector_shift;
        bytes[109] = cluster_shift;
        bytes[110] = fats;
        bytes[510] = 0x55;
        bytes[511] = 0xAA;
        bytes.extend(body);
        let volume_sectors = (bytes.len() >> sector_shift) as u64;
        bytes[72..80].copy_from_slice(&volume_sectors.to_le_bytes());
        let sector = 1_usize << sector_shift.clamp(9, 12);
        if bytes.len() >= 12 * sector {
            let checksum = boot_checksum(&bytes[..11 * sector]);
            for at in (11 * sector..12 * sector).step_by(4) {
                bytes[at..at + 4].copy_from_slice(&checksum.to_le_bytes());
            }
        }
        check_bounded(&bytes);
    }
}

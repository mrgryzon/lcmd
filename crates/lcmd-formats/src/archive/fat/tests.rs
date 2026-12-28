#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::test_builder as builder;
use super::*;

use builder::{Built, DEFAULT_MTIME, FatBuilder, Preset};

fn open(bytes: &[u8]) -> Result<FatVolume, FatError> {
    FatVolume::open(
        &mut Cursor::new(bytes),
        Region::whole(bytes.len() as u64),
        true,
    )
}

fn scan_with(bytes: &[u8], limits: Limits) -> Result<(VolumeInfo, Vec<FatEntry>), FatError> {
    let volume = open(bytes)?;
    let mut entries = Vec::new();
    let info = volume.scan(
        &mut Cursor::new(bytes),
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok::<(), FatError>(())
        },
    )?;
    Ok((info, entries))
}

fn scan_all(bytes: &[u8]) -> Result<(VolumeInfo, Vec<FatEntry>), FatError> {
    scan_with(bytes, Limits::default())
}

fn error_of(bytes: &[u8]) -> String {
    match scan_all(bytes) {
        Ok((_, entries)) => panic!("scanned {:?}", paths(&entries)),
        Err(error) => error.to_string(),
    }
}

fn find<'a>(entries: &'a [FatEntry], path: &str) -> &'a FatEntry {
    entries
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| panic!("{path} not in {:?}", paths(entries)))
}

fn paths(entries: &[FatEntry]) -> Vec<&str> {
    let mut paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    paths.sort_unstable();
    paths
}

fn read(bytes: &[u8], entry: &FatEntry) -> io::Result<Vec<u8>> {
    let volume = open(bytes).unwrap();
    let mut out = Vec::new();
    volume
        .file_reader(Cursor::new(bytes), entry.first_cluster, entry.size)
        .read_to_end(&mut out)?;
    Ok(out)
}

fn contents(bytes: &[u8], path: &str) -> Vec<u8> {
    let (_, entries) = scan_all(bytes).unwrap();
    let entry = find(&entries, path);
    let data = read(bytes, entry).unwrap();
    assert_eq!(data.len() as u64, entry.size);
    data
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

fn sample() -> FatBuilder {
    FatBuilder::floppy()
        .label("LCMD DISK")
        .file("README.TXT", b"read me\n")
        .file("notes.txt", b"lower case short name")
        .file("A long file name.text", b"long")
        .file("DOCS/Guide with spaces.md", b"# Guide\n")
        .file("DOCS/DEEP/INNER.BIN", &[1, 2, 3])
        .file("frag.bin", &pattern(5000))
        .fragmented("frag.bin")
        .file("EMPTY.TXT", b"")
        .dir("NOTHING")
        .file("hidden.sys", b"h")
        .attributes(
            "hidden.sys",
            builder::ATTR_HIDDEN | builder::ATTR_SYSTEM | builder::ATTR_READ_ONLY,
        )
}

#[test]
fn floppy_images_list_long_names_folders_and_attributes() {
    let built = sample().build();
    assert_eq!(built.bytes.len(), 1_474_560);
    let volume = open(&built.bytes).unwrap();
    assert_eq!(volume.geometry.fat_type, FatType::Fat12);
    assert!(volume.geometry.has_bpb);
    let (info, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(info.label.as_deref(), Some("LCMD DISK"));
    assert_eq!(
        paths(&entries),
        [
            "A long file name.text",
            "DOCS",
            "DOCS/DEEP",
            "DOCS/DEEP/INNER.BIN",
            "DOCS/Guide with spaces.md",
            "EMPTY.TXT",
            "NOTHING",
            "README.TXT",
            "frag.bin",
            "hidden.sys",
            "notes.txt",
        ]
    );
    assert!(find(&entries, "DOCS").is_dir);
    assert_eq!(find(&entries, "EMPTY.TXT").first_cluster, 0);
    let hidden = find(&entries, "hidden.sys");
    assert_eq!(
        hidden.attributes,
        ATTR_HIDDEN | ATTR_SYSTEM | ATTR_READ_ONLY
    );
    assert_eq!(find(&entries, "README.TXT").attributes, ATTR_ARCHIVE);
    assert_eq!(
        find(&entries, "README.TXT").modified,
        Some(UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME as u64))
    );
    assert_eq!(contents(&built.bytes, "README.TXT"), b"read me\n");
    assert_eq!(contents(&built.bytes, "DOCS/DEEP/INNER.BIN"), [1, 2, 3]);
    assert_eq!(contents(&built.bytes, "A long file name.text"), b"long");
    assert_eq!(contents(&built.bytes, "EMPTY.TXT"), b"");
}

#[test]
fn fragmented_files_follow_their_chain() {
    let built = sample().build();
    let first = built.files["frag.bin"];
    // Stored backwards: the first cluster's successor comes before it.
    assert_eq!(built.fat(first), first - 1);
    assert_eq!(contents(&built.bytes, "frag.bin"), pattern(5000));
    // Contiguous files are read in runs.
    let big = FatBuilder::floppy()
        .file("BIG.BIN", &pattern(300_000))
        .build();
    assert_eq!(contents(&big.bytes, "BIG.BIN"), pattern(300_000));
}

#[test]
fn other_floppy_formats_and_fat16_and_fat32_volumes() {
    for preset in [
        Preset::Floppy720,
        Preset::Dos1Floppy360,
        Preset::Fat16,
        Preset::Fat32Small,
        Preset::Fat32,
    ] {
        let built = FatBuilder::new(preset)
            .label("VOL")
            .file("Some folder/Long name inside.txt", b"inside")
            .file("TOP.DAT", &pattern(70_000))
            .fragmented("TOP.DAT")
            .build();
        let volume = open(&built.bytes).unwrap();
        let expected = match preset {
            Preset::Fat16 => FatType::Fat16,
            Preset::Fat32Small | Preset::Fat32 => FatType::Fat32,
            _ => FatType::Fat12,
        };
        assert_eq!(volume.geometry.fat_type, expected, "{preset:?}");
        assert_eq!(volume.geometry.has_bpb, preset != Preset::Dos1Floppy360);
        let (info, entries) = scan_all(&built.bytes).unwrap();
        assert_eq!(info.label.as_deref(), Some("VOL"), "{preset:?}");
        assert_eq!(
            paths(&entries),
            ["Some folder", "Some folder/Long name inside.txt", "TOP.DAT"],
            "{preset:?}"
        );
        assert_eq!(
            contents(&built.bytes, "Some folder/Long name inside.txt"),
            b"inside"
        );
        assert_eq!(
            contents(&built.bytes, "TOP.DAT"),
            pattern(70_000),
            "{preset:?}"
        );
    }
    // A FAT32 volume with clusters above 65 535 uses the high word.
    let mut builder = FatBuilder::new(Preset::Fat32);
    builder = builder.file("FILL.BIN", &vec![0; 34_000_000]);
    let built = builder.file("LATE.TXT", b"late").build();
    assert!(built.files["LATE.TXT"] > 0xFFFF);
    assert_eq!(contents(&built.bytes, "LATE.TXT"), b"late");
}

#[test]
fn detection_by_boot_sector() {
    let built = sample().build();
    assert!(probe(&built.bytes[..HEAD_BYTES], built.bytes.len() as u64, false).is_some());
    // Not FAT: zeros, random bytes, text, a TAR header.
    let len = 1_474_560;
    let zeros = vec![0_u8; HEAD_BYTES];
    assert!(probe(&zeros, len, true).is_none());
    let text = b"Lorem ipsum dolor sit amet ".repeat(40);
    assert!(probe(&text, len, true).is_none());
    let mut tar = vec![0_u8; HEAD_BYTES];
    tar[..8].copy_from_slice(b"file.txt");
    tar[257..262].copy_from_slice(b"ustar");
    assert!(probe(&tar, len, true).is_none());
    let mut state = 0x1234_5678_u32;
    for _ in 0..200 {
        let random: Vec<u8> = (0..HEAD_BYTES)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        assert!(probe(&random, len, true).is_none());
    }
    // Each field of the parameter block is checked.
    let head = &built.bytes[..HEAD_BYTES];
    let broken = |at: usize, values: &[u8]| -> bool {
        let mut head = head.to_vec();
        head[at..at + values.len()].copy_from_slice(values);
        probe(&head, len, true).is_some()
    };
    assert!(!broken(11, &[0x00, 0x01]), "256 bytes per sector");
    assert!(!broken(11, &[0x00, 0x03]), "768 bytes per sector");
    assert!(!broken(13, &[3]), "3 sectors per cluster");
    assert!(!broken(13, &[0]), "0 sectors per cluster");
    assert!(!broken(14, &[0, 0]), "no reserved sector");
    assert!(!broken(16, &[0]), "no FAT");
    assert!(!broken(16, &[3]), "three FATs");
    assert!(!broken(21, &[0x12]), "media descriptor");
    assert!(!broken(19, &[0x41, 0x0B]), "more sectors than the file");
    assert!(!broken(22, &[1, 0]), "FAT too small for the clusters");
    let mut no_jump = head.to_vec();
    no_jump[0] = 0;
    assert!(
        probe(&no_jump, len, true).is_some(),
        "the boot signature suffices"
    );
    no_jump[510] = 0;
    assert!(
        probe(&no_jump, len, true).is_none(),
        "neither jump nor signature"
    );
    assert!(broken(21, &[0xF9]), "another media descriptor");
    // A truncated image does not hold its sectors.
    assert!(probe(head, len - 512, true).is_none());
    // DOS 1.x floppies only with a floppy name.
    let dos1 = FatBuilder::new(Preset::Dos1Floppy360)
        .file("A.TXT", b"a")
        .build();
    let dos1_len = dos1.bytes.len() as u64;
    assert!(probe(&dos1.bytes[..HEAD_BYTES], dos1_len, true).is_some());
    assert!(probe(&dos1.bytes[..HEAD_BYTES], dos1_len, false).is_none());
    assert!(probe(&dos1.bytes[..HEAD_BYTES], dos1_len + 512, true).is_none());
    let mut wrong_media = dos1.bytes[..HEAD_BYTES].to_vec();
    wrong_media[512] = 0xF9;
    assert!(probe(&wrong_media, dos1_len, true).is_none());
    assert!(has_floppy_suffix("disk.ima"));
    assert!(has_floppy_suffix("a.vfd"));
    assert!(!has_floppy_suffix(".img"));
    assert!(!has_floppy_suffix("disk.iso"));
}

#[test]
fn long_names_fall_back_to_the_short_name() {
    let name = "A long file name.text";
    let base = sample().build();
    let short = base.short_names[name].clone();
    let slot = base.long_names[name];
    // A wrong checksum.
    let mut built = base.clone();
    built.bytes[slot + 13] ^= 0xFF;
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(entries.iter().any(|entry| entry.path == short), "{short}");
    // Slots out of order: the first slot without the "last" flag.
    let mut built = base.clone();
    built.bytes[slot] &= !0x40;
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(entries.iter().any(|entry| entry.path == short));
    // An unpaired surrogate, a slash, a backslash, a colon, a control character:
    // never used.
    for unit in [
        0xD800_u16,
        u16::from(b'/'),
        u16::from(b'\\'),
        u16::from(b':'),
        0x0007,
    ] {
        let mut built = base.clone();
        built.bytes[slot + 1..slot + 3].copy_from_slice(&unit.to_le_bytes());
        let (_, entries) = scan_all(&built.bytes).unwrap();
        assert!(entries.iter().any(|entry| entry.path == short), "{unit:#x}");
    }
    // A deleted slot in front of the short entry breaks the run.
    let mut built = base;
    built.bytes[slot] = 0xE5;
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(entries.iter().any(|entry| entry.path == short));
}

#[test]
fn short_names_deleted_entries_and_code_page_437() {
    let mut built = sample().build();
    // Deleted.
    let at = built.entries["README.TXT"];
    built.bytes[at] = 0xE5;
    // 0x05 stands for 0xE5 (σ in code page 437); 0x81 is ü.
    let at = built.entries["EMPTY.TXT"];
    built.bytes[at] = 0x05;
    built.bytes[at + 1] = 0x81;
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(!entries.iter().any(|entry| entry.path == "README.TXT"));
    assert!(
        entries.iter().any(|entry| entry.path == "σüPTY.TXT"),
        "{:?}",
        paths(&entries)
    );
    // The end marker hides everything after it.
    let mut built = sample().build();
    let at = built.entries["DOCS"];
    built.bytes[at] = 0;
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(!entries.iter().any(|entry| entry.path.starts_with("DOCS")));
}

#[test]
fn unsafe_short_names_fail_the_scan() {
    for bytes in [
        &b"A/B     TXT"[..],
        b"\x01BC     TXT",
        b"           ",
        b"A\\B     TXT",
        b"C:      TXT",
    ] {
        let mut built = sample().build();
        let at = built.entries["README.TXT"];
        built.bytes[at..at + 11].copy_from_slice(bytes);
        assert!(error_of(&built.bytes).contains("unsafe name"), "{bytes:?}");
    }
    // `.` and `..` entries are skipped, not followed, anywhere.
    let mut built = sample().build();
    let at = built.entries["NOTHING"];
    built.bytes[at..at + 11].copy_from_slice(b"..         ");
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(!entries.iter().any(|entry| entry.path == "NOTHING"));
}

/// Fills the free entries of the folder cluster `cluster` with empty files, so
/// that the scan follows the chain past it.
fn fill_folder(built: &mut Built, cluster: u32) {
    let start = built.cluster_offset(cluster);
    for at in (start..start + built.cluster_bytes).step_by(32) {
        if built.bytes[at] == 0 {
            built.bytes[at..at + 11].copy_from_slice(b"FILLER  TXT");
            built.bytes[at + 11] = 0x20;
        }
    }
}

#[test]
fn folder_loops_fail_the_scan() {
    // A folder entry pointing at its parent.
    let mut built = sample().build();
    let deep_parent = built.dirs["DOCS"];
    built.set_entry_cluster("DOCS/DEEP", deep_parent);
    assert!(error_of(&built.bytes).contains("loop"));
    // A folder's chain pointing back at itself.
    let mut built = sample().build();
    let docs = built.dirs["DOCS"];
    built.set_fat(docs, docs);
    fill_folder(&mut built, docs);
    assert!(error_of(&built.bytes).contains("loop"));
    // Two folders sharing clusters.
    let mut built = sample().build();
    let docs = built.dirs["DOCS"];
    built.set_entry_cluster("NOTHING", docs);
    assert!(error_of(&built.bytes).contains("loop"));
    // FAT32: the root's chain loops.
    let mut built = FatBuilder::new(Preset::Fat32Small)
        .file("A.TXT", b"a")
        .build();
    let root = built.dirs[""];
    built.set_fat(root, root);
    fill_folder(&mut built, root);
    assert!(error_of(&built.bytes).contains("loop"));
}

#[test]
fn folder_chains_with_invalid_clusters_fail_the_scan() {
    let cases: [(u32, &str); 4] = [
        (0, "free cluster"),
        (0xFF7, "bad cluster"),
        (1, "outside the data area"),
        (0xFF0, "outside the data area"),
    ];
    for (value, message) in cases {
        let mut built = sample().build();
        let docs = built.dirs["DOCS"];
        built.set_fat(docs, value);
        fill_folder(&mut built, docs);
        assert!(error_of(&built.bytes).contains(message), "{value:#x}");
    }
    // A folder entry outside the data area, or at cluster 0.
    for cluster in [0, 1, 5000] {
        let mut built = sample().build();
        built.set_entry_cluster("NOTHING", cluster);
        assert!(
            error_of(&built.bytes).contains("outside the data area"),
            "{cluster}"
        );
    }
}

#[test]
fn file_chains_are_checked_while_reading() {
    let base = sample().build();
    let read_frag = |built: &Built| {
        let (_, entries) = scan_all(&built.bytes).unwrap();
        read(&built.bytes, find(&entries, "frag.bin"))
            .unwrap_err()
            .to_string()
    };
    let first = base.files["frag.bin"];
    let second = base.fat(first);
    // A loop.
    let mut built = base.clone();
    built.set_fat(second, first);
    assert!(read_frag(&built).contains("loop"));
    // A loop of one contiguous cluster.
    let mut built = FatBuilder::floppy()
        .file("BIG.BIN", &pattern(20_000))
        .build();
    let big = built.files["BIG.BIN"];
    built.set_fat(big + 3, big + 1);
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert!(
        read(&built.bytes, find(&entries, "BIG.BIN"))
            .unwrap_err()
            .to_string()
            .contains("loop")
    );
    // Ends early, free, bad, reserved, outside.
    for (value, message) in [
        (base.end(), "ends before the end"),
        (0, "free cluster"),
        (0xFF7, "bad cluster"),
        (1, "outside the data area"),
        (4000, "outside the data area"),
    ] {
        let mut built = base.clone();
        built.set_fat(second, value);
        assert!(read_frag(&built).contains(message), "{value:#x}");
    }
    // First cluster and size checked by the scan.
    let mut built = base.clone();
    built.set_entry_cluster("README.TXT", 1);
    assert!(error_of(&built.bytes).contains("outside the data area"));
    let mut built = base.clone();
    built.set_entry_u32("README.TXT", 28, u32::MAX);
    assert!(error_of(&built.bytes).contains("larger than the disk image"));
    // A truncated image: the data is gone.
    let mut built = base;
    let end = built.cluster_offset(first) + 512;
    built.bytes.truncate(end);
    assert!(
        open(&built.bytes).is_err(),
        "sectors beyond the end of the file"
    );
}

#[test]
fn reading_stops_at_the_declared_size() {
    let mut built = FatBuilder::floppy().file("A.BIN", &pattern(3000)).build();
    built.set_entry_u32("A.BIN", 28, 1000);
    assert_eq!(contents(&built.bytes, "A.BIN"), pattern(1000));
}

#[test]
fn depth_entry_and_path_limits() {
    let mut deep = String::from("D");
    for _ in 0..70 {
        deep.push_str("/D");
    }
    let built = FatBuilder::floppy()
        .file(&format!("{deep}/F"), b"f")
        .build();
    assert!(error_of(&built.bytes).contains("nesting limit"));
    let mut ok = String::from("D");
    for _ in 0..60 {
        ok.push_str("/D");
    }
    let built = FatBuilder::floppy().file(&format!("{ok}/F"), b"f").build();
    assert!(scan_all(&built.bytes).is_ok());
    // Entry limit.
    let mut many = FatBuilder::floppy();
    for index in 0..50 {
        many = many.file(&format!("F{index}"), b"");
    }
    let built = many.build();
    let limits = Limits {
        max_records: 20,
        max_depth: MAX_DEPTH,
    };
    assert!(
        scan_with(&built.bytes, limits)
            .unwrap_err()
            .to_string()
            .contains("entry limit")
    );
}

#[test]
fn cancellation_stops_the_scan() {
    let built = sample().build();
    let volume = open(&built.bytes).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = volume.scan(
        &mut Cursor::new(&built.bytes),
        Limits::default(),
        &cancel,
        &mut |_| Ok::<(), FatError>(()),
    );
    assert!(matches!(result, Err(FatError::Cancelled)));
}

#[test]
fn volumes_inside_a_larger_image() {
    let built = sample().build();
    let mut image = vec![0xAA_u8; 4096];
    image.extend(&built.bytes);
    image.extend(vec![0x55; 4096]);
    let region = Region {
        offset: 4096,
        len: built.bytes.len() as u64,
    };
    let volume = FatVolume::open(&mut Cursor::new(&image), region, false).unwrap();
    let mut entries = Vec::new();
    volume
        .scan(
            &mut Cursor::new(&image),
            Limits::default(),
            &CancelToken::default(),
            &mut |entry| {
                entries.push(entry);
                Ok::<(), FatError>(())
            },
        )
        .unwrap();
    let frag = find(&entries, "frag.bin");
    let mut out = Vec::new();
    volume
        .file_reader(Cursor::new(&image), frag.first_cluster, frag.size)
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, pattern(5000));
    // The region must lie inside the image and the volume inside the region.
    let short = Region {
        offset: 4096,
        len: 1000,
    };
    assert!(FatVolume::open(&mut Cursor::new(&image), short, false).is_err());
}

/// Counts the bytes read, to check that the work is bounded.
struct Counting<'a> {
    inner: Cursor<&'a [u8]>,
    read: u64,
}

impl Read for Counting<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count as u64;
        Ok(count)
    }
}

impl Seek for Counting<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

/// Scans `bytes` and reads every file: no panic, bounded reads, checked paths.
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
    let _ = volume.scan(&mut reader, limits, &CancelToken::default(), &mut |entry| {
        for name in entry.path.split('/') {
            assert!(is_safe_name(name), "{:?}", entry.path);
        }
        assert!(entry.size <= volume.geometry.data_bytes());
        entries.push(entry);
        Ok::<(), FatError>(())
    });
    let size = bytes.len() as u64;
    let lookups = u64::from(volume.geometry.clusters) + 2;
    assert!(
        reader.read <= size + lookups * FAT_BLOCK,
        "read {} of {size}",
        reader.read
    );
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        let mut out = Vec::new();
        let mut file = volume.file_reader(Cursor::new(bytes), entry.first_cluster, entry.size);
        if file.read_to_end(&mut out).is_ok() {
            assert_eq!(out.len() as u64, entry.size);
        }
        assert!(out.len() as u64 <= entry.size);
    }
}

fn fixtures() -> Vec<Built> {
    vec![
        sample().build(),
        FatBuilder::new(Preset::Fat32Small)
            .label("F32")
            .file("Dir one/Long file name number one.txt", &pattern(3000))
            .fragmented("Dir one/Long file name number one.txt")
            .file("Dir one/sub/x", b"x")
            .build(),
        FatBuilder::new(Preset::Floppy720)
            .file("A/B/C/D.TXT", &pattern(2000))
            .file("Ünïcode name.txt", b"u")
            .build(),
    ]
}

/// Byte ranges worth corrupting: the boot sector, the FATs, the root folder and
/// every folder cluster.
fn metadata_ranges(built: &Built) -> Vec<(usize, usize)> {
    let mut ranges = vec![(0, 512), (built.fats[0], built.fat_bytes.min(4096))];
    if built.data_start > built.root_start {
        ranges.push((built.root_start, built.data_start - built.root_start));
    }
    for &cluster in built.dirs.values().filter(|&&cluster| cluster >= 2) {
        ranges.push((built.cluster_offset(cluster), built.cluster_bytes));
    }
    ranges
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn corrupted_metadata_never_panics(
        index in 0_usize..3,
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let fixtures = fixtures();
        let built = &fixtures[index];
        let ranges = metadata_ranges(built);
        let mut bytes = built.bytes.clone();
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            bytes[start + at.index(len)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes);
    }

    #[test]
    fn random_volumes_with_a_parameter_block_never_panic(
        spc_shift in 0_u32..8,
        reserved in 1_u16..4,
        fats in 1_u8..3,
        root in 0_u16..64,
        fat_sectors in 0_u16..12,
        fat32_sectors in 0_u32..12,
        root_cluster in 0_u32..64,
        body in prop::collection::vec(any::<u8>(), 0..65_536),
    ) {
        let mut bytes = vec![0_u8; 512];
        bytes[0] = 0xEB;
        bytes[11..13].copy_from_slice(&512_u16.to_le_bytes());
        bytes[13] = 1 << spc_shift;
        bytes[14..16].copy_from_slice(&reserved.to_le_bytes());
        bytes[16] = fats;
        bytes[17..19].copy_from_slice(&(root * 16).to_le_bytes());
        bytes[21] = 0xF8;
        bytes[22..24].copy_from_slice(&fat_sectors.to_le_bytes());
        bytes[36..40].copy_from_slice(&fat32_sectors.to_le_bytes());
        bytes[44..48].copy_from_slice(&root_cluster.to_le_bytes());
        let total = (512 + body.len()) / 512;
        bytes[19..21].copy_from_slice(&(total as u16).to_le_bytes());
        bytes.extend(body);
        check_bounded(&bytes);
    }
}

#[test]
fn visited_runs_merge_and_detect_repeats() {
    let mut visited = Visited::new();
    for cluster in [5, 7, 6, 2, 3, 100] {
        assert!(visited.insert(cluster), "{cluster}");
    }
    assert_eq!(visited.runs.len(), 3, "{:?}", visited.runs);
    for cluster in [2, 3, 5, 6, 7, 100] {
        assert!(!visited.insert(cluster), "{cluster}");
    }
    assert!(visited.insert(4));
    assert_eq!(visited.runs.len(), 2);
    assert!(visited.insert(u32::MAX));
    assert!(!visited.insert(u32::MAX));
}

/// Creation times (with the hundredths of a second) and access dates are read
/// from the directory entry; zero (never set) fields give none.
#[test]
fn creation_and_access_times_are_read() {
    let mut built = sample().build();
    // README.TXT: created 2024-01-02 03:04:07.50 (odd second and
    // hundredths: 150), last accessed 2024-01-05.
    built.set_entry_u16("README.TXT", 16, (44 << 9) | (1 << 5) | 2);
    built.set_entry_u16("README.TXT", 14, (3 << 11) | (4 << 5) | 3);
    let at = built.entries["README.TXT"] + 13;
    built.bytes[at] = 150;
    built.set_entry_u16("README.TXT", 18, (44 << 9) | (1 << 5) | 5);
    // notes.txt: no creation or access date.
    built.set_entry_u16("notes.txt", 16, 0);
    built.set_entry_u16("notes.txt", 18, 0);
    let (_, entries) = scan_all(&built.bytes).unwrap();
    let readme = find(&entries, "README.TXT");
    assert_eq!(
        readme.created,
        Some(UNIX_EPOCH + Duration::from_millis(1_704_164_646_000 + 1_500))
    );
    assert_eq!(
        readme.accessed,
        Some(UNIX_EPOCH + Duration::from_hours(473_448))
    );
    let notes = find(&entries, "notes.txt");
    assert_eq!((notes.created, notes.accessed), (None, None));
}

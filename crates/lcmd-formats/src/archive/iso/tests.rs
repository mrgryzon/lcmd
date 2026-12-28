#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::*;

use super::test_builder as builder;

use builder::{Built, DEFAULT_MTIME, IsoBuilder};

fn scan_with(bytes: &[u8], limits: Limits) -> Result<(Volume, Vec<IsoEntry>), IsoError> {
    let mut entries = Vec::new();
    let volume = scan(
        &mut Cursor::new(bytes),
        bytes.len() as u64,
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok::<(), IsoError>(())
        },
    )?;
    Ok((volume, entries))
}

fn scan_all(bytes: &[u8]) -> Result<(Volume, Vec<IsoEntry>), IsoError> {
    scan_with(bytes, Limits::default())
}

fn find<'a>(entries: &'a [IsoEntry], path: &str) -> &'a IsoEntry {
    entries
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| {
            panic!(
                "{path} not in {:?}",
                entries.iter().map(|e| &e.path).collect::<Vec<_>>()
            )
        })
}

fn paths(entries: &[IsoEntry]) -> Vec<&str> {
    let mut paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    paths.sort_unstable();
    paths
}

fn contents(bytes: &[u8], entry: &IsoEntry) -> Vec<u8> {
    let IsoEntryKind::File(extents) = &entry.kind else {
        panic!("{} is not a file", entry.path);
    };
    let mut out = Vec::new();
    ExtentReader::new(Cursor::new(bytes), extents.clone())
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out.len() as u64, entry.size);
    out
}

fn message(result: Result<(Volume, Vec<IsoEntry>), IsoError>) -> String {
    match result {
        Ok((_, entries)) => panic!("scan succeeded: {:?}", paths(&entries)),
        Err(error) => error.to_string(),
    }
}

fn sample() -> IsoBuilder {
    IsoBuilder::new("Sample disc")
        .file("Readme.txt", b"read me\n")
        .file("docs/Guide with spaces.md", b"# guide\n")
        .file_with("docs/deep/tool.sh", b"#!/bin/sh\n", 0o4755, 1000, 100)
        .dir("empty")
        .symlink("link", "docs/Guide with spaces.md")
        .symlink("absolute", "/etc/passwd")
        .symlink("docs/up", "../Readme.txt")
        .mtime("Readme.txt", 1_000_000_000)
}

#[test]
fn rock_ridge_names_modes_links_and_times() {
    let built = sample().build();
    let (volume, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(volume.names, NameSource::RockRidge);
    assert_eq!(volume.label.as_deref(), Some("Sample disc"));
    assert_eq!(
        paths(&entries),
        [
            "Readme.txt",
            "absolute",
            "docs",
            "docs/Guide with spaces.md",
            "docs/deep",
            "docs/deep/tool.sh",
            "docs/up",
            "empty",
            "link",
        ]
    );
    let readme = find(&entries, "Readme.txt");
    assert_eq!(contents(&built.bytes, readme), b"read me\n");
    assert_eq!(readme.mode, Some(0o100_644));
    assert_eq!(
        readme.modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
    );
    let tool = find(&entries, "docs/deep/tool.sh");
    assert_eq!(tool.mode, Some(0o104_755));
    assert_eq!((tool.uid, tool.gid), (Some(1000), Some(100)));
    assert_eq!(contents(&built.bytes, tool), b"#!/bin/sh\n");
    assert_eq!(
        find(&entries, "docs").modified,
        Some(UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME.unsigned_abs()))
    );
    assert_eq!(find(&entries, "docs").kind, IsoEntryKind::Dir);
    assert_eq!(find(&entries, "docs").mode, Some(0o040_755));
    assert_eq!(
        find(&entries, "link").kind,
        IsoEntryKind::Symlink("docs/Guide with spaces.md".into())
    );
    assert_eq!(find(&entries, "link").mode, Some(0o120_777));
    assert_eq!(
        find(&entries, "absolute").kind,
        IsoEntryKind::Symlink("/etc/passwd".into())
    );
    assert_eq!(
        find(&entries, "docs/up").kind,
        IsoEntryKind::Symlink("../Readme.txt".into())
    );
}

#[test]
fn rock_ridge_entries_in_continuation_areas() {
    let built = sample().continuation_areas(true).build();
    assert!(built.records["Readme.txt"].continuation.is_some());
    let (volume, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(volume.names, NameSource::RockRidge);
    assert!(paths(&entries).contains(&"docs/Guide with spaces.md"));
    assert_eq!(
        find(&entries, "link").kind,
        IsoEntryKind::Symlink("docs/Guide with spaces.md".into())
    );
    assert_eq!(
        find(&entries, "Readme.txt").modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
    );
}

#[test]
fn joliet_names_when_there_is_no_rock_ridge() {
    let long = "A long Joliet file name with Mixed Case and ünïcode.txt";
    let built = IsoBuilder::new("Joliet volume")
        .rock_ridge(false)
        .file(&format!("Folder/{long}"), b"joliet")
        .file("plain.txt", b"x")
        .build();
    let (volume, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(volume.names, NameSource::Joliet);
    assert_eq!(volume.label.as_deref(), Some("Joliet volume"));
    assert_eq!(
        paths(&entries),
        ["Folder", &format!("Folder/{long}"), "plain.txt"]
    );
    let file = find(&entries, &format!("Folder/{long}"));
    assert_eq!(contents(&built.bytes, file), b"joliet");
    assert_eq!(file.mode, None, "no permissions without Rock Ridge");
    assert_eq!(
        file.modified,
        Some(UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME.unsigned_abs()))
    );
}

#[test]
fn plain_iso_names_lose_their_version_and_trailing_dot() {
    let built = IsoBuilder::new("plain")
        .rock_ridge(false)
        .joliet(false)
        .file("readme", b"no extension")
        .file("data.bin", b"bin")
        .dir("sub")
        .file("sub/x.txt", b"x")
        .build();
    let (volume, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(volume.names, NameSource::Iso9660);
    assert_eq!(volume.label.as_deref(), Some("PLAIN"));
    assert_eq!(paths(&entries), ["DATA.BIN", "README", "SUB", "SUB/X.TXT"]);
    assert_eq!(
        contents(&built.bytes, find(&entries, "README")),
        b"no extension"
    );
}

#[test]
fn rock_ridge_is_preferred_over_joliet() {
    let built = IsoBuilder::new("both").file("MixedCase.txt", b"m").build();
    let (volume, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(volume.names, NameSource::RockRidge);
    assert_eq!(paths(&entries), ["MixedCase.txt"]);
}

#[test]
fn multi_extent_files_are_read_as_one() {
    let data: Vec<u8> = (0..20_000_u32).map(|i| (i * 7 % 251) as u8).collect();
    for gap in [false, true] {
        let built = IsoBuilder::new("multi")
            .max_extent(4096, gap)
            .file("big.bin", &data)
            .file("after.txt", b"after")
            .build();
        let (_, entries) = scan_all(&built.bytes).unwrap();
        let big = find(&entries, "big.bin");
        let IsoEntryKind::File(extents) = &big.kind else {
            panic!("not a file");
        };
        assert_eq!(extents.len(), 5);
        assert_eq!(big.size, 20_000);
        assert_eq!(contents(&built.bytes, big), data);
        assert_eq!(
            contents(&built.bytes, find(&entries, "after.txt")),
            b"after"
        );
    }
}

#[test]
fn hybrid_images_with_a_boot_sector_are_recognised() {
    let mut mbr = vec![0; 512];
    mbr[0] = 0x33;
    mbr[1] = 0xED;
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    let built = IsoBuilder::new("hybrid")
        .system_area(&mbr)
        .file("boot.cfg", b"cfg")
        .build();
    let mut reader = Cursor::new(&built.bytes);
    let ids = descriptor_ids(&mut reader, built.bytes.len() as u64).unwrap();
    assert_eq!(classify(&ids), Some(DiscKind::Iso9660));
    assert_eq!(paths(&scan_all(&built.bytes).unwrap().1), ["boot.cfg"]);
}

#[test]
fn udf_and_other_content_are_classified() {
    let udf = builder::udf_recognition_only();
    let ids = descriptor_ids(&mut Cursor::new(&udf), udf.len() as u64).unwrap();
    assert_eq!(classify(&ids), Some(DiscKind::Udf));
    assert_eq!(message(scan_all(&udf)), UDF_NEEDS_TOOL_MESSAGE);
    // A UDF bridge: ISO 9660 descriptors first, then the UDF sequence.
    let id = |kind: u8, text: &[u8; 5]| {
        let mut id = [kind; 6];
        id[1..].copy_from_slice(text);
        id
    };
    assert_eq!(
        classify(&[
            id(1, b"CD001"),
            id(255, b"CD001"),
            id(0, b"BEA01"),
            id(0, b"NSR02"),
            id(0, b"TEA01"),
        ]),
        Some(DiscKind::Iso9660)
    );
    assert_eq!(
        classify(&[id(0, b"BEA01"), id(0, b"NSR03"), id(0, b"TEA01")]),
        Some(DiscKind::Udf)
    );
    // NSR without an extended area is not UDF.
    assert_eq!(classify(&[id(0, b"NSR02")]), None);
    for short in [Vec::new(), vec![0; 100], vec![0; 40_000]] {
        let ids = descriptor_ids(&mut Cursor::new(&short), short.len() as u64).unwrap();
        assert_eq!(classify(&ids), None);
    }
    assert_eq!(
        message(scan_all(&vec![0; 40_000])),
        "not an ISO 9660 disc image"
    );
    assert!(scan_all(&[]).is_err());
    // A supplementary descriptor first is not a primary volume.
    assert_eq!(classify(&[[2, b'C', b'D', b'0', b'0', b'1']]), None);
    assert_eq!(
        classify(&[
            [0, b'C', b'D', b'0', b'0', b'1'],
            [1, b'C', b'D', b'0', b'0', b'1']
        ]),
        Some(DiscKind::Iso9660)
    );
}

#[test]
fn relocated_directories_appear_in_their_original_place() {
    let mut built = IsoBuilder::new("relocated")
        .dir("a")
        .file("a/deep", b"")
        .file("rr_moved/deep/f.txt", b"relocated")
        .build();
    let deep_sector = built.directory_sector("rr_moved/deep");
    // Turn the placeholder's PX (44 bytes) into CL + padding, and the relocated
    // directory's PX into RE + padding.
    let placeholder = built.records["a/deep"].system_use;
    assert_eq!(&built.bytes[placeholder..placeholder + 2], b"PX");
    let mut cl = vec![b'C', b'L', 12, 1];
    cl.extend_from_slice(&deep_sector.to_le_bytes());
    cl.extend_from_slice(&deep_sector.to_be_bytes());
    cl.extend_from_slice(&[b'P', b'D', 32, 1]);
    cl.resize(44, 0);
    built.bytes[placeholder..placeholder + 44].copy_from_slice(&cl);
    let moved = built.records["rr_moved/deep"].system_use;
    let mut re = vec![b'R', b'E', 4, 1, b'P', b'D', 40, 1];
    re.resize(44, 0);
    built.bytes[moved..moved + 44].copy_from_slice(&re);
    let (_, entries) = scan_all(&built.bytes).unwrap();
    assert_eq!(paths(&entries), ["a", "a/deep", "a/deep/f.txt", "rr_moved"]);
    assert_eq!(find(&entries, "a/deep").kind, IsoEntryKind::Dir);
    assert_eq!(
        contents(&built.bytes, find(&entries, "a/deep/f.txt")),
        b"relocated"
    );

    // A child link to the root is a loop, not an endless walk.
    let root_sector = built.directory_sector("");
    built.bytes[placeholder + 4..placeholder + 8].copy_from_slice(&root_sector.to_le_bytes());
    assert_eq!(message(scan_all(&built.bytes)), "disc image directory loop");
    // A child link to something that is not a directory.
    let file_sector = built.data["rr_moved/deep/f.txt"] as u32;
    built.bytes[placeholder + 4..placeholder + 8].copy_from_slice(&file_sector.to_le_bytes());
    assert!(scan_all(&built.bytes).is_err());
    // Outside the image.
    built.bytes[placeholder + 4..placeholder + 8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(scan_all(&built.bytes).is_err());
}

// Malformed images: each case fails with an error (or skips padding), never panics.

const LBA: usize = 2;
const DATA_LENGTH: usize = 10;

#[test]
fn zero_record_length_skips_to_the_next_sector() {
    let mut built = sample().build();
    let readme = built.records["Readme.txt"].offset;
    built.bytes[readme] = 0;
    let (_, entries) = scan_all(&built.bytes).unwrap();
    // The rest of the root's sector is treated as padding.
    assert!(!paths(&entries).contains(&"Readme.txt"));
}

#[test]
fn short_and_overlong_records_are_refused() {
    for length in [1_u8, 20, 33] {
        let mut built = sample().build();
        let readme = built.records["Readme.txt"].offset;
        built.bytes[readme] = length;
        assert_eq!(
            message(scan_all(&built.bytes)),
            "malformed directory record in disc image",
            "length {length}"
        );
    }
    // Longer than what is left of the directory extent.
    let mut built = IsoBuilder::new("one")
        .rock_ridge(false)
        .joliet(false)
        .file("a", b"a")
        .build();
    let (start, len) = built.directories[""];
    let readme = built.records["a"].offset;
    built.bytes[readme] = 254;
    let root = 16 * 2048 + 156 + DATA_LENGTH;
    built.bytes[root..root + 4].copy_from_slice(&((readme - start + 100) as u32).to_le_bytes());
    assert!(len >= readme - start + 100);
    assert_eq!(
        message(scan_all(&built.bytes)),
        "malformed directory record in disc image"
    );
    // A name longer than the record.
    let mut built = sample().build();
    let readme = built.records["Readme.txt"].offset;
    built.bytes[readme + 32] = 250;
    assert_eq!(
        message(scan_all(&built.bytes)),
        "malformed directory record in disc image"
    );
    built.bytes[readme + 32] = 0;
    assert_eq!(
        message(scan_all(&built.bytes)),
        "malformed directory record in disc image"
    );
}

#[test]
fn extents_outside_the_image_are_refused() {
    let built = sample().build();
    let size = built.bytes.len() as u32;
    for (path, field, value, expected) in [
        (
            "Readme.txt",
            LBA,
            0x00FF_FFFF,
            "disc image file lies outside the image",
        ),
        (
            "Readme.txt",
            DATA_LENGTH,
            u32::MAX,
            "disc image file lies outside the image",
        ),
        (
            "Readme.txt",
            DATA_LENGTH,
            size,
            "disc image file lies outside the image",
        ),
        (
            "docs",
            LBA,
            0x00FF_FFFF,
            "disc image directory lies outside the image",
        ),
        (
            "docs",
            DATA_LENGTH,
            u32::MAX,
            "disc image directory lies outside the image",
        ),
    ] {
        let mut built = built.clone();
        built.set_record_u32(path, field, value);
        assert_eq!(message(scan_all(&built.bytes)), expected, "{path} {field}");
    }
    // A root directory outside the image.
    let mut bytes = built.bytes.clone();
    bytes[16 * 2048 + 156 + 2..16 * 2048 + 156 + 6].copy_from_slice(&u32::MAX.to_le_bytes());
    // Without a readable primary root there is no Rock Ridge: the Joliet tree is
    // used, and when its root is outside the image too, the scan fails.
    assert_eq!(scan_all(&bytes).unwrap().0.names, NameSource::Joliet);
    bytes[17 * 2048 + 156 + 2..17 * 2048 + 156 + 6].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        message(scan_all(&bytes)),
        "disc image directory lies outside the image"
    );
}

#[test]
fn directory_loops_are_refused() {
    let built = sample().build();
    // A subdirectory pointing back at the root, and one pointing at itself.
    let root = built.directory_sector("");
    let docs = built.directory_sector("docs");
    for (path, sector) in [("docs", root), ("docs/deep", docs), ("empty", docs)] {
        let mut built = built.clone();
        built.set_record_u32(path, LBA, sector);
        assert_eq!(
            message(scan_all(&built.bytes)),
            "disc image directory loop",
            "{path}"
        );
    }
}

#[test]
fn deep_nesting_is_limited() {
    let deep: Vec<&str> = std::iter::repeat_n("d", 70).collect();
    let path = format!("{}/leaf.txt", deep.join("/"));
    let built = IsoBuilder::new("deep")
        .joliet(false)
        .file(&path, b"x")
        .build();
    assert_eq!(
        message(scan_all(&built.bytes)),
        "disc image directory nesting limit exceeded"
    );
    let limits = Limits {
        max_depth: 80,
        ..Limits::default()
    };
    let (_, entries) = scan_with(&built.bytes, limits).unwrap();
    assert!(entries.iter().any(|entry| entry.path == path));
}

#[test]
fn long_paths_are_refused() {
    // Rock Ridge names of 200 bytes, 25 levels deep: more than 4096 bytes.
    let name = "n".repeat(200);
    let deep: Vec<&str> = std::iter::repeat_n(name.as_str(), 25).collect();
    let path = format!("{}/leaf", deep.join("/"));
    let built = IsoBuilder::new("long")
        .joliet(false)
        .continuation_areas(true)
        .file(&path, b"x")
        .build();
    assert_eq!(message(scan_all(&built.bytes)), "disc image path too long");
}

#[test]
fn record_count_is_limited() {
    let mut builder = IsoBuilder::new("many");
    for index in 0..50 {
        builder = builder.file(&format!("f{index}"), b"");
    }
    let built = builder.build();
    let limits = Limits {
        max_records: 20,
        ..Limits::default()
    };
    assert_eq!(
        message(scan_with(&built.bytes, limits)),
        "archive entry limit exceeded"
    );
    assert_eq!(scan_all(&built.bytes).unwrap().1.len(), 50);
}

#[test]
fn unsafe_rock_ridge_names_are_refused() {
    let built = sample().build();
    let readme = &built.records["Readme.txt"];
    // NM follows the 44-byte PX entry: signature, length, version, flags, name.
    let nm = readme.system_use + 44;
    assert_eq!(&built.bytes[nm..nm + 2], b"NM");
    for (flags, first, expected) in [
        (0, b'/', "unsafe name in disc image"),
        (0, 0, "unsafe name in disc image"),
        (0, b'\n', "unsafe name in disc image"),
        (0x04, b'R', "unsafe name in disc image"),
        (0x02, b'R', "unsafe name in disc image"),
    ] {
        let mut built = built.clone();
        built.bytes[nm + 4] = flags;
        built.bytes[nm + 5] = first;
        assert_eq!(message(scan_all(&built.bytes)), expected, "{flags} {first}");
    }
    // ".." spelled out.
    let mut dotdot = built.clone();
    let len = usize::from(dotdot.bytes[nm + 2]);
    dotdot.bytes[nm + 2] = 7;
    dotdot.bytes[nm + 5..nm + 7].copy_from_slice(b"..");
    // Keep the following entries reachable: a padding entry fills the gap.
    dotdot.bytes[nm + 7] = b'P';
    dotdot.bytes[nm + 8] = b'D';
    dotdot.bytes[nm + 9] = (len - 7) as u8;
    dotdot.bytes[nm + 10] = 1;
    assert_eq!(
        message(scan_all(&dotdot.bytes)),
        "unsafe name in disc image"
    );
    // An empty name.
    let mut empty = built.clone();
    empty.bytes[nm + 2] = 5;
    empty.bytes[nm + 5] = b'P';
    empty.bytes[nm + 6] = b'D';
    empty.bytes[nm + 7] = (len - 5) as u8;
    empty.bytes[nm + 8] = 1;
    assert_eq!(message(scan_all(&empty.bytes)), "unsafe name in disc image");
}

#[test]
fn malformed_rock_ridge_entries_are_refused() {
    let built = sample().build();
    let su = built.records["Readme.txt"].system_use;
    for length in [0_u8, 3, 250] {
        let mut built = built.clone();
        built.bytes[su + 2] = length;
        assert_eq!(
            message(scan_all(&built.bytes)),
            "malformed Rock Ridge entry in disc image",
            "length {length}"
        );
    }
    // A symbolic link whose component runs past its entry, or that is empty.
    let link = built.records["link"].system_use;
    let mut at = link;
    while &built.bytes[at..at + 2] != b"SL" {
        at += usize::from(built.bytes[at + 2]);
    }
    let mut broken = built.clone();
    broken.bytes[at + 6] = 200;
    assert_eq!(
        message(scan_all(&broken.bytes)),
        "malformed symbolic link in disc image"
    );
    let mut empty = built.clone();
    let len = usize::from(empty.bytes[at + 2]);
    empty.bytes[at + 2] = 5;
    empty.bytes[at + 5] = b'P';
    empty.bytes[at + 6] = b'D';
    empty.bytes[at + 7] = (len - 5) as u8;
    empty.bytes[at + 8] = 1;
    assert_eq!(
        message(scan_all(&empty.bytes)),
        "malformed symbolic link in disc image"
    );
}

#[test]
fn continuation_loops_and_bad_continuations_are_refused() {
    let built = sample().continuation_areas(true).build();
    let record = built.records["Readme.txt"];
    let area = record.continuation.unwrap();
    let ce = built.bytes[record.offset..record.offset + usize::from(built.bytes[record.offset])]
        .windows(2)
        .rposition(|w| w == b"CE")
        .unwrap()
        + record.offset;
    let sector = (area / 2048) as u32;
    // The continuation area ends with a CE pointing at itself.
    let mut looped = built.clone();
    let mut entry = vec![b'C', b'E', 28, 1];
    for value in [sector, 0, 28] {
        entry.extend_from_slice(&value.to_le_bytes());
        entry.extend_from_slice(&value.to_be_bytes());
    }
    looped.bytes[area..area + 28].copy_from_slice(&entry);
    looped.set_record_u32("Readme.txt", ce - record.offset + 20, 28);
    assert_eq!(
        message(scan_all(&looped.bytes)),
        "Rock Ridge continuation loop"
    );
    for (field, value) in [(4, u32::MAX), (12, u32::MAX), (20, 4096), (4, 0x00FF_FFFF)] {
        let mut bad = built.clone();
        bad.set_record_u32("Readme.txt", ce - record.offset + field, value);
        assert_eq!(
            message(scan_all(&bad.bytes)),
            "Rock Ridge continuation lies outside the image",
            "field {field}"
        );
    }
}

#[test]
fn incomplete_multi_extent_files_are_refused() {
    let data = vec![7; 10_000];
    let built = IsoBuilder::new("multi")
        .max_extent(4096, false)
        .file("big.bin", &data)
        .build();
    let (start, len) = built.directories[""];
    let directory = &built.bytes[start..start + len];
    // The last section of big.bin: the last record with that identifier.
    let mut offsets = Vec::new();
    let mut at = 0;
    while at < directory.len() && directory[at] != 0 {
        offsets.push(at);
        at += usize::from(directory[at]);
    }
    let last = start + *offsets.last().unwrap();
    let mut open = built.clone();
    open.bytes[last + 25] |= 0x80;
    assert_eq!(
        message(scan_all(&open.bytes)),
        "incomplete multi-extent file in disc image"
    );
    let mut renamed = built.clone();
    renamed.bytes[last + 33] = b'X';
    assert_eq!(
        message(scan_all(&renamed.bytes)),
        "incomplete multi-extent file in disc image"
    );
}

#[test]
fn interleaved_files_and_odd_block_sizes_are_refused() {
    let mut built = sample().build();
    let readme = built.records["Readme.txt"].offset;
    built.bytes[readme + 26] = 1;
    assert_eq!(
        message(scan_all(&built.bytes)),
        "interleaved files in disc images are not supported"
    );
    let mut built = sample().build();
    built.bytes[16 * 2048 + 128..16 * 2048 + 130].copy_from_slice(&512_u16.to_le_bytes());
    assert_eq!(
        message(scan_all(&built.bytes)),
        "unsupported disc image block size"
    );
}

#[test]
fn truncated_images_fail_cleanly() {
    let built = sample().build();
    for keep in (0..built.bytes.len()).step_by(997) {
        let _ = scan_all(&built.bytes[..keep]);
    }
}

#[test]
fn cancellation_stops_the_scan() {
    let built = sample().build();
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = scan(
        &mut Cursor::new(&built.bytes),
        built.bytes.len() as u64,
        Limits::default(),
        &cancel,
        &mut |_| Ok::<(), IsoError>(()),
    );
    assert!(matches!(result, Err(IsoError::Cancelled)));
}

#[test]
fn record_times_are_converted() {
    assert_eq!(record_time([0; 7]), None);
    // 2024-01-02 03:04:05 at UTC+1 (4 quarters).
    assert_eq!(
        record_time([124, 1, 2, 4, 4, 5, 4]),
        Some(UNIX_EPOCH + Duration::from_secs(1_704_164_645))
    );
    assert_eq!(record_time([124, 13, 2, 4, 4, 5, 0]), None);
    assert_eq!(record_time([124, 1, 2, 4, 4, 5, 100]), None);
    assert_eq!(
        long_time(b"2024010203040500\0"),
        Some(UNIX_EPOCH + Duration::from_secs(1_704_164_645))
    );
    assert_eq!(long_time(b"0000000000000000\0"), None);
    assert_eq!(long_time(b"20240102"), None);
    // Before 1970.
    assert!(record_time([60, 1, 1, 0, 0, 0, 0]).is_some());
}

#[test]
fn extent_reader_reports_truncation() {
    let bytes = vec![1; 100];
    let mut reader = ExtentReader::new(
        Cursor::new(&bytes),
        vec![Extent { start: 10, len: 20 }, Extent { start: 90, len: 20 }],
    );
    let mut out = Vec::new();
    let error = reader.read_to_end(&mut out).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(out.len(), 30);
}

/// A reader that counts the bytes read through it.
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
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.inner.seek(from)
    }
}

/// Scans `bytes` with small limits: never panics, and reads a bounded amount.
fn check_bounded(bytes: &[u8]) {
    let mut reader = Counting {
        inner: Cursor::new(bytes),
        read: 0,
    };
    let mut entries = 0_usize;
    let limits = Limits {
        max_records: 10_000,
        max_depth: MAX_DEPTH,
    };
    let result = scan(
        &mut reader,
        bytes.len() as u64,
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries += 1;
            // Paths are made of checked names.
            assert_ne!(entry.path, "");
            for name in entry.path.split('/') {
                assert!(!name.is_empty() && name != "." && name != "..");
                assert!(!name.contains('\0'));
            }
            if let IsoEntryKind::File(extents) = &entry.kind {
                for extent in extents {
                    assert!(extent.start + extent.len <= bytes.len() as u64);
                }
            }
            Ok::<(), IsoError>(())
        },
    );
    let _ = result;
    assert!(entries <= 10_000);
    let size = bytes.len() as u64;
    // Descriptors, the root check, directories and continuations each at most
    // once over the image.
    let bound = 3 * size + (MAX_DESCRIPTORS as u64 + 4) * SECTOR;
    assert!(reader.read <= bound, "read {} of {size}", reader.read);
}

fn fixtures() -> Vec<Built> {
    vec![
        sample().build(),
        sample().continuation_areas(true).build(),
        IsoBuilder::new("multi")
            .max_extent(2048, true)
            .file("big", &[9; 9000])
            .file("dir/x", b"x")
            .build(),
        IsoBuilder::new("joliet")
            .rock_ridge(false)
            .file("Some/Long name.txt", b"x")
            .build(),
    ]
}

/// Byte ranges worth corrupting: descriptors, directories, continuation areas.
fn metadata_ranges(built: &Built) -> Vec<(usize, usize)> {
    let mut ranges = vec![(16 * 2048, 3 * 2048)];
    ranges.extend(built.directories.values().copied());
    ranges.extend(
        built
            .records
            .values()
            .filter_map(|record| record.continuation.map(|at| (at, 2048))),
    );
    ranges
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn corrupted_metadata_never_panics(
        index in 0_usize..4,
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
    fn random_images_with_a_signature_never_panic(
        body in prop::collection::vec(any::<u8>(), 0..24_576),
        descriptor in prop::collection::vec(any::<u8>(), 2048),
    ) {
        let mut bytes = vec![0; 16 * 2048];
        let mut descriptor = descriptor;
        descriptor[0] = 1;
        descriptor[1..6].copy_from_slice(b"CD001");
        descriptor[128..130].copy_from_slice(&2048_u16.to_le_bytes());
        bytes.extend(descriptor);
        bytes.extend(body);
        check_bounded(&bytes);
    }
}

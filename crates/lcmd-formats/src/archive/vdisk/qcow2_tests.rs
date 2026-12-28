#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read, Seek, SeekFrom};

use proptest::prelude::*;

#[path = "../../../tests/support/qcow2_builder.rs"]
mod builder;

use builder::{
    BuiltQcow2, QCOW2_COMPRESSED, QCOW2_COPIED, QCOW2_ZERO, Qcow2, qcow2_header, qcow2_sparse,
};

use super::super::tests::{
    Counting, check_bounded, deflate, files, folders, gpt_disk, logical_bytes, mbr_disk, message,
    open as open_image, pattern,
};
use super::super::{
    Category, DiskImage, Scheme, Scope, diagnose_image, has_disk_suffix, image_facts, open_disk,
    probe,
};
use super::*;

/// A change to an image.
type Edit = Box<dyn Fn(&mut Vec<u8>)>;
/// Ranges (start, length) of an image.
type Ranges = Vec<(usize, usize)>;

fn zstd(data: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(data, 3).unwrap()
}

fn be64_at(bytes: &[u8], at: usize) -> u64 {
    be64(bytes, at)
}

fn set_be32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn set_be64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_be_bytes());
}

/// Reads the whole disk of `bytes`, or the error.
fn read_disk(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let disk = open_disk(&mut Cursor::new(bytes), bytes.len() as u64, QCOW2)
        .map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    disk.reader(Cursor::new(bytes))
        .read_to_end(&mut out)
        .map_err(|error| error.to_string())?;
    Ok(out)
}

fn variants() -> Vec<(&'static str, Qcow2)> {
    let base = Qcow2::default();
    vec![
        ("version 3, 64 KiB", base),
        ("version 2", Qcow2 { version: 2, ..base }),
        (
            "512 B clusters",
            Qcow2 {
                cluster_bits: 9,
                ..base
            },
        ),
        (
            "4 KiB clusters",
            Qcow2 {
                cluster_bits: 12,
                ..base
            },
        ),
        (
            "2 MiB clusters",
            Qcow2 {
                cluster_bits: 21,
                ..base
            },
        ),
        (
            "deflate",
            Qcow2 {
                compress: Some(deflate),
                ..base
            },
        ),
        (
            "deflate, 512 B clusters",
            Qcow2 {
                compress: Some(deflate),
                cluster_bits: 9,
                ..base
            },
        ),
        (
            "zstd",
            Qcow2 {
                compress: Some(zstd),
                compression_type: 1,
                cluster_bits: 12,
                ..base
            },
        ),
        (
            "zero clusters",
            Qcow2 {
                zero_flag: true,
                ..base
            },
        ),
        (
            "extended L2",
            Qcow2 {
                extended_l2: true,
                cluster_bits: 14,
                ..base
            },
        ),
        (
            "extended L2, 64 KiB",
            Qcow2 {
                extended_l2: true,
                ..base
            },
        ),
    ]
}

#[test]
fn qcow2_images_read_like_the_raw_disk() {
    let disk = mbr_disk();
    for (name, options) in variants() {
        let built = options.build(&disk.bytes);
        assert_eq!(read_disk(&built.bytes).unwrap(), disk.bytes, "{name}");
        assert_eq!(logical_bytes(&built.bytes, QCOW2), disk.bytes, "{name}");
        let image = open_image(&built.bytes, QCOW2).unwrap();
        assert_eq!(image.scheme, Some(Scheme::Mbr), "{name}");
        assert_eq!(folders(&image)[0], "Partition 1 – FAT12 – 1.41 MiB");
        let files = files(&built.bytes, QCOW2, 0);
        assert_eq!(
            files[0],
            ("Docs/Long name.txt".to_owned(), pattern(5000)),
            "{name}"
        );
    }
    let gpt = gpt_disk();
    let built = Qcow2::default().build(&gpt.bytes);
    assert_eq!(read_disk(&built.bytes).unwrap(), gpt.bytes);
}

#[test]
fn zero_flags_and_zero_subclusters_hide_the_data_under_them() {
    let disk = mbr_disk();
    for options in [
        Qcow2 {
            zero_flag: true,
            ..Qcow2::default()
        },
        Qcow2 {
            extended_l2: true,
            ..Qcow2::default()
        },
    ] {
        let built = options.build(&disk.bytes);
        // The builder fills zero (sub)clusters with 0xEE: there are some.
        assert!(
            built
                .bytes
                .windows(512)
                .any(|w| w.iter().all(|b| *b == 0xEE))
        );
        assert_eq!(read_disk(&built.bytes).unwrap(), disk.bytes);
    }
    // Version 2 has no zero flag: the bit is damage there.
    let mut built = Qcow2 {
        version: 2,
        ..Qcow2::default()
    }
    .build(&disk.bytes);
    let entry = be64_at(&built.bytes, built.l2[0]);
    set_be64(&mut built.bytes, built.l2[0], entry | QCOW2_ZERO);
    assert!(read_disk(&built.bytes).is_err());
}

#[test]
fn refusals_carry_the_raw_values_for_a_diagnosis() {
    let disk = mbr_disk();
    let good = Qcow2::default().build(&disk.bytes);
    let diagnose = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.bytes.clone();
        edit(&mut bytes);
        let error = open_image(&bytes, QCOW2).unwrap_err();
        let mut reader = Cursor::new(bytes.as_slice());
        let image = image_facts(QCOW2, &mut reader, bytes.len() as u64);
        diagnose_image(image, &error)
    };
    // Unknown incompatible feature bits, each with its value.
    let diagnosis = diagnose(&|bytes| set_be64(bytes, 72, (1 << 5) | (1 << 63) | 1));
    assert_eq!(diagnosis.category, Category::Features);
    let items: Vec<_> = diagnosis
        .items
        .iter()
        .map(|item| (item.name.as_str(), item.value.as_deref().unwrap()))
        .collect();
    assert_eq!(
        items,
        [
            ("incompatible_features bit 5", "0x20"),
            ("incompatible_features bit 63", "0x8000000000000000"),
        ]
    );
    assert!(diagnosis.facts.iter().any(|fact| {
        fact.label == "Incompatible features" && fact.value == "0x8000000000000021"
    }));
    assert_eq!(diagnosis.scope, Scope::Image);
    assert_eq!(diagnosis.image.as_ref().unwrap().kind, "archive/qcow2");
    assert_eq!(diagnosis.title(), "Disk image features not supported");
    // Encryption: an unknown method.
    let diagnosis = diagnose(&|bytes| set_be32(bytes, 32, 3));
    assert_eq!(diagnosis.category, Category::Encrypted);
    assert_eq!(diagnosis.items[0].name, "crypt_method");
    assert_eq!(diagnosis.items[0].value.as_deref(), Some("3"));
    assert_eq!(diagnosis.title(), "Encrypted disk image");
    // LUKS without the header extension that says where its header is.
    let diagnosis = diagnose(&|bytes| set_be32(bytes, 32, 2));
    assert_eq!(diagnosis.category, Category::Encrypted);
    assert!(diagnosis.items[0].name.contains("missing"));
    // A damaged image: no features named.
    let diagnosis = diagnose(&|bytes| set_be64(bytes, 72, 1 << 1));
    assert_eq!(diagnosis.category, Category::Damaged);
    // A backing file, not looked for (opened from memory): the stored name.
    let diagnosis = diagnose(&|bytes| {
        bytes[512..515].copy_from_slice(b"top");
        set_be64(bytes, 8, 512);
        set_be32(bytes, 16, 3);
    });
    assert_eq!(
        diagnosis.category,
        Category::ParentImage(super::super::ParentProblem::Missing)
    );
    assert_eq!(diagnosis.items[0].name, "stored reference");
    assert_eq!(diagnosis.items[0].value.as_deref(), Some("top"));
    // A damaged backing file name: its offset and size.
    let diagnosis = diagnose(&|bytes| {
        set_be64(bytes, 8, 512);
        set_be32(bytes, 16, 5000);
    });
    assert_eq!(diagnosis.category, Category::Damaged);
    assert_eq!(diagnosis.items[1].name, "backing_file_size");
    assert_eq!(diagnosis.items[1].value.as_deref(), Some("5000"));
}

#[test]
fn refusals_say_why() {
    let disk = mbr_disk();
    let good = Qcow2::default().build(&disk.bytes);
    let refused = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.bytes.clone();
        edit(&mut bytes);
        message(open_image(&bytes, QCOW2))
    };
    // A backing file (not looked for: the image is not a local file): its
    // name is shown.
    let name = b"base image.qcow2";
    let with_backing = |bytes: &mut Vec<u8>| {
        bytes[512..512 + name.len()].copy_from_slice(name);
        set_be64(bytes, 8, 512);
        set_be32(bytes, 16, name.len() as u32);
    };
    assert_eq!(
        refused(&with_backing),
        "The parent image base image.qcow2 of this differencing image was not found"
    );
    // A name outside the header cluster, too long, empty, with a NUL or not
    // UTF-8: damaged.
    for (at, len, text) in [
        (u64::MAX - 4, 16, &b""[..]),
        (512, 0, b""),
        (512, 5000, b""),
        (65_530, 16, b""),
        (512, 3, b"a\0b"),
        (512, 3, b"a\xFFb"),
    ] {
        let edit = |bytes: &mut Vec<u8>| {
            bytes[512..512 + text.len()].copy_from_slice(text);
            set_be64(bytes, 8, at);
            set_be32(bytes, 16, len);
        };
        assert_eq!(refused(&edit), BACKING_MESSAGE);
    }
    // Encrypted: legacy AES is locked (a password is needed), LUKS needs
    // its header extension, other methods are refused.
    for (method, reason) in [
        (1, crypt::LOCKED_IMAGE_MESSAGE),
        (2, CRYPTO_HEADER_MESSAGE),
        (3, CRYPT_METHOD_MESSAGE),
        (u32::MAX, CRYPT_METHOD_MESSAGE),
    ] {
        assert_eq!(
            refused(&|bytes: &mut Vec<u8>| set_be32(bytes, 32, method)),
            reason
        );
    }
    let feature = |bits: u64| move |bytes: &mut Vec<u8>| set_be64(bytes, 72, bits);
    // An external data file without its name extension.
    assert_eq!(refused(&feature(1 << 2)), DATA_FILE_NAME_MESSAGE);
    // With it, but read from memory (no folder to find it in).
    let with_data_file = |bytes: &mut Vec<u8>| {
        set_be64(bytes, 72, 1 << 2);
        let header = be32(bytes, 100) as usize;
        set_be32(bytes, header, 0x4441_5441);
        set_be32(bytes, header + 4, 8);
        bytes[header + 8..header + 16].copy_from_slice(b"data.img");
        set_be64(bytes, header + 16, 0);
    };
    assert_eq!(refused(&with_data_file), EXTERNAL_DATA_MESSAGE);
    assert_eq!(refused(&feature(1 << 1)), CORRUPT_MESSAGE);
    assert_eq!(refused(&feature(1 << 5)), FEATURES_MESSAGE);
    assert_eq!(refused(&feature(1 << 63)), FEATURES_MESSAGE);
    // The dirty bit only means stale refcounts: the image opens.
    let mut dirty = good.bytes.clone();
    feature(1)(&mut dirty);
    assert_eq!(read_disk(&dirty).unwrap(), disk.bytes);
    // Compatible and autoclear features do not matter.
    let mut compatible = good.bytes.clone();
    set_be64(&mut compatible, 80, u64::MAX);
    set_be64(&mut compatible, 88, u64::MAX);
    assert_eq!(read_disk(&compatible).unwrap(), disk.bytes);
    assert_eq!(
        refused(&|bytes: &mut Vec<u8>| set_be32(bytes, 4, 1)),
        "only QCOW2 images of versions 2 and 3 are supported"
    );
    // Compression types: zstd needs its feature bit; others are unknown.
    for (kind, bits) in [(1, 0), (2, 1 << 3)] {
        let edit = |bytes: &mut Vec<u8>| {
            bytes[104] = kind;
            set_be64(bytes, 72, bits);
        };
        assert_eq!(refused(&edit), "unsupported QCOW2 compression type");
    }
    // Snapshots are ignored: the active state is read.
    let mut snapshots = good.bytes.clone();
    set_be32(&mut snapshots, 60, 1000);
    set_be64(&mut snapshots, 64, u64::MAX);
    assert_eq!(read_disk(&snapshots).unwrap(), disk.bytes);
}

#[test]
fn malformed_headers_and_tables_fail() {
    let disk = mbr_disk();
    let good = Qcow2::default().build(&disk.bytes);
    let l1 = good.l1;
    let l2 = good.l2[0];
    let len = good.bytes.len() as u64;
    let cases: Vec<(Edit, &str)> = vec![
        (
            Box::new(|b| set_be32(b, 20, 8)),
            "unsupported QCOW2 cluster size",
        ),
        (
            Box::new(|b| set_be32(b, 20, 22)),
            "unsupported QCOW2 cluster size",
        ),
        (
            Box::new(|b| set_be32(b, 20, 40)),
            "unsupported QCOW2 cluster size",
        ),
        (Box::new(|b| set_be32(b, 100, 72)), "header is damaged"),
        (Box::new(|b| set_be32(b, 100, 1 << 20)), "header is damaged"),
        (Box::new(|b| b.truncate(80)), "outside the image"),
        (Box::new(|b| b.truncate(40)), "not a QCOW2 image"),
        // The L1 table past the end, too small for the disk, misaligned, in
        // the header, too large.
        (
            Box::new(move |b| set_be64(b, 40, len - 4)),
            "L1 table lies outside the image",
        ),
        (
            Box::new(|b| set_be64(b, 40, u64::MAX - 7)),
            "L1 table lies outside the image",
        ),
        (
            Box::new(|b| set_be32(b, 36, 0)),
            "L1 table is smaller than the disk",
        ),
        (
            Box::new(move |b| set_be64(b, 40, l1 as u64 + 512)),
            "L1 table is not aligned",
        ),
        (Box::new(|b| set_be64(b, 40, 0)), "overlaps the header"),
        (
            Box::new(|b| {
                set_be64(b, 24, 1 << 60);
                set_be32(b, 36, u32::MAX);
            }),
            "L1 table is too large",
        ),
        (
            Box::new(|b| {
                set_be64(b, 24, 1 << 50);
                set_be32(b, 36, u32::MAX);
            }),
            "L1 table lies outside the image",
        ),
        // L1 entries: reserved bits, misaligned, past the end, on the header
        // or the L1 table.
        (
            Box::new(move |b| set_be64(b, l1, l2 as u64 | 1 << 60)),
            "L1 table is damaged",
        ),
        (
            Box::new(move |b| set_be64(b, l1, l2 as u64 + 512)),
            "not aligned",
        ),
        (
            Box::new(move |b| set_be64(b, l1, len.next_multiple_of(65536))),
            "L2 table lies outside the image",
        ),
        (
            Box::new(move |b| set_be64(b, l1, (1 << 55) - 65536)),
            "L2 table lies outside the image",
        ),
        (Box::new(move |b| set_be64(b, l1, l1 as u64)), "overlaps"),
        // Extended L2 entries with too small clusters.
        (
            Box::new(|b| {
                set_be32(b, 20, 13);
                set_be64(b, 72, 1 << 4);
            }),
            "unsupported QCOW2 cluster size",
        ),
    ];
    for (edit, expected) in cases {
        let mut bytes = good.bytes.clone();
        edit(&mut bytes);
        let error = message(open_image(&bytes, QCOW2));
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

/// The image `built` with L2 entry `index` of the first table set to `entry`
/// (and its bitmap to `bitmap` with extended entries).
fn with_entry(built: &BuiltQcow2, index: usize, entry: u64) -> Vec<u8> {
    let mut bytes = built.bytes.clone();
    set_be64(&mut bytes, built.l2[0] + index * 8, entry);
    bytes
}

#[test]
fn bad_l2_entries_fail_when_read() {
    let disk = mbr_disk();
    let good = Qcow2::default().build(&disk.bytes);
    let len = good.bytes.len() as u64;
    let data = good.data[0] as u64;
    let l2 = good.l2[0] as u64;
    let l1 = good.l1 as u64;
    for (entry, expected) in [
        (data + 512, "not aligned"),
        (data | 1 << 4, "L2 table is damaged"),
        (data | 1 << 57, "L2 table is damaged"),
        (
            len.next_multiple_of(65536) | QCOW2_COPIED,
            "outside the image",
        ),
        ((1 << 55) - 65536, "outside the image"),
        (65536, "overlaps the image tables"),
        (l1, "overlaps the image tables"),
        (l2, "overlaps the image tables"),
        // Compressed: the offset past the image, on the tables.
        (QCOW2_COMPRESSED | (len + 10), "outside the image"),
        (QCOW2_COMPRESSED | ((1 << 40) - 1), "outside the image"),
        (QCOW2_COMPRESSED | 0x64, "overlaps the image tables"),
        (QCOW2_COMPRESSED | (l2 + 8), "overlaps the image tables"),
        // Data that is not deflate.
        (QCOW2_COMPRESSED | data, ""),
    ] {
        let bytes = with_entry(&good, 0, entry);
        let error = read_disk(&bytes).unwrap_err();
        assert!(error.contains(expected), "{entry:#x} {expected}: {error}");
        // Opening the disk fails too (the partition table is in cluster 0),
        // never panics.
        let _ = open_image(&bytes, QCOW2);
    }
    // A compressed cluster whose sectors reach past the image reads what the
    // image has: the last cluster of a compressed image.
    let compressed = Qcow2 {
        compress: Some(deflate),
        ..Qcow2::default()
    }
    .build(&disk.bytes);
    let last = *compressed.data.last().unwrap();
    let table = compressed.l2.last().unwrap();
    let slot = (0..compressed.cluster / 8)
        .map(|index| table + index * 8)
        .find(|slot| be64_at(&compressed.bytes, *slot) & ((1 << 54) - 1) == last as u64)
        .unwrap();
    let mut bytes = compressed.bytes.clone();
    let entry = be64_at(&bytes, slot);
    set_be64(&mut bytes, slot, entry | (0xFF << 54));
    assert_eq!(read_disk(&bytes).unwrap(), disk.bytes);
    // Cut inside the compressed data: an error, no panic.
    let mut cut = compressed.bytes.clone();
    cut.truncate(last + 4);
    assert!(read_disk(&cut).is_err());
    // A data cluster cut off by the end of the image.
    let mut cut = good.bytes.clone();
    cut.truncate(*good.data.last().unwrap() + 100);
    assert!(read_disk(&cut).unwrap_err().contains("outside the image"));
}

#[test]
fn bad_subcluster_bitmaps_fail_when_read() {
    let disk = mbr_disk();
    let built = Qcow2 {
        extended_l2: true,
        ..Qcow2::default()
    }
    .build(&disk.bytes);
    let l2 = built.l2[0];
    let mut both = built.bytes.clone();
    set_be64(&mut both, l2 + 8, 1 | 1 << 32);
    assert!(read_disk(&both).unwrap_err().contains("bitmap is damaged"));
    let mut no_cluster = built.bytes.clone();
    set_be64(&mut no_cluster, l2, 0);
    set_be64(&mut no_cluster, l2 + 8, 1);
    assert!(read_disk(&no_cluster).unwrap_err().contains("no cluster"));
    let mut zero_bit = built.bytes.clone();
    let entry = be64_at(&zero_bit, l2);
    set_be64(&mut zero_bit, l2, entry | QCOW2_ZERO);
    assert!(read_disk(&zero_bit).unwrap_err().contains("damaged"));
    // Unallocated subclusters without the zero bit read as zeros (there is no
    // backing file).
    let mut unallocated = built.bytes.clone();
    set_be64(&mut unallocated, l2 + 8, 0);
    let read = read_disk(&unallocated).unwrap();
    assert!(read[..built.cluster].iter().all(|byte| *byte == 0));
    assert_eq!(read[built.cluster..], disk.bytes[built.cluster..]);
}

#[test]
fn huge_sparse_images_open_reading_only_their_header_and_l1_table() {
    let size = 16_u64 << 40;
    let bytes = qcow2_sparse(size, 16);
    assert!(bytes.len() <= 512 * 1024, "{}", bytes.len());
    let mut counting = Counting::new(&bytes);
    let disk = open_disk(&mut counting, bytes.len() as u64, QCOW2).unwrap();
    assert_eq!(disk.size, size);
    assert!(counting.read <= bytes.len() as u64, "{}", counting.read);
    let mut reader = disk.reader(Counting::new(&bytes));
    reader.seek(SeekFrom::Start(size / 2)).unwrap();
    let mut buffer = [0xAA; 4096];
    reader.read_exact(&mut buffer).unwrap();
    assert!(buffer.iter().all(|byte| *byte == 0));
    assert_eq!(
        reader.get_ref().read,
        0,
        "sparse reads touch no image bytes"
    );
    let image = open_image(&bytes, QCOW2).unwrap();
    assert_eq!(image.scheme, None);
    // A huge virtual size in a tiny file: the L1 table cannot be there.
    let mut tiny = qcow2_header(3, 16, 1 << 61, u32::MAX, 65536);
    tiny.truncate(4096);
    assert!(message(open_image(&tiny, QCOW2)).contains("L1 table"));
    // An empty disk.
    let empty = qcow2_header(3, 16, 0, 0, 0);
    assert_eq!(read_disk(&empty).unwrap(), b"");
}

#[test]
fn l2_tables_are_read_on_demand() {
    // 512-byte clusters: an L2 table covers 32 KiB, so the disk has many.
    let disk: Vec<u8> = (0..4 << 20)
        .map(|index: u32| (index / 512) as u8 | 1)
        .collect();
    let built = Qcow2 {
        cluster_bits: 9,
        ..Qcow2::default()
    }
    .build(&disk);
    assert_eq!(built.l2.len(), 128);
    let len = built.bytes.len() as u64;
    let mut counting = Counting::new(&built.bytes);
    let image = open_disk(&mut counting, len, QCOW2).unwrap();
    // Only the header and the L1 table were read.
    assert!(counting.read <= 1024 + 128 * 8, "{}", counting.read);
    let mut reader = image.reader(Counting::new(&built.bytes));
    let mut buffer = vec![0; 512];
    for offset in (0..disk.len() as u64).step_by(32 * 1024) {
        reader.seek(SeekFrom::Start(offset)).unwrap();
        reader.read_exact(&mut buffer).unwrap();
        assert_eq!(buffer, disk[offset as usize..offset as usize + 512]);
    }
    // One table and one cluster per L2 table: nothing read twice.
    assert_eq!(reader.get_ref().read, 128 * 512 * 2);
    let mut out = Vec::new();
    reader.rewind().unwrap();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out, disk);
}

#[test]
fn the_l2_cache_is_bounded() {
    // 2 MiB clusters: three L2 tables of 2 MiB (all clusters unallocated),
    // more than the cache keeps.
    let cluster = 2 << 20;
    let cover = 1_u64 << 39;
    let mut bytes = qcow2_sparse(3 * cover, 21);
    let l1 = cluster;
    for index in 0..3 {
        let table = bytes.len();
        bytes.resize(table + cluster, 0);
        set_be64(&mut bytes, l1 + index * 8, table as u64 | QCOW2_COPIED);
    }
    let len = bytes.len() as u64;
    let mut cursor = Cursor::new(&bytes);
    let layout = layout(&mut cursor, len).unwrap();
    let l1 = read_l1(&mut cursor, len, &layout).unwrap();
    let map = Arc::new(Qcow2Map {
        layout,
        image_len: len,
        data_len: None,
        l1: Arc::from(l1),
        cache: Mutex::new(L2Cache::default()),
    });
    let disk = Disk::new(3 * cover, map.clone());
    let mut reader = disk.reader(Counting::new(&bytes));
    let mut byte = [0xAA; 1];
    for round in 0..2 {
        for index in 0..3 {
            reader.seek(SeekFrom::Start(index * cover + 12345)).unwrap();
            reader.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [0]);
            let cached = map.cache.lock().unwrap().tables.len();
            assert!(
                cached <= L2_CACHE_BYTES / cluster,
                "{round} {index}: {cached}"
            );
        }
    }
    // Every table was read again in the second round: 6 reads of 2 MiB.
    assert_eq!(reader.get_ref().read, 6 * cluster as u64);
    // Within a table, the cache answers.
    reader.seek(SeekFrom::Start(2 * cover + 99_999)).unwrap();
    reader.read_exact(&mut byte).unwrap();
    assert_eq!(reader.get_ref().read, 6 * cluster as u64);
}

#[test]
fn qcow2_images_are_recognised_by_content() {
    let disk = mbr_disk();
    let built = Qcow2::default().build(&disk.bytes);
    let len = built.bytes.len() as u64;
    assert_eq!(probe(&built.bytes[..1024], &[], len), Some(QCOW2));
    // Version 1 too, to be refused with a reason.
    let mut version1 = built.bytes[..1024].to_vec();
    set_be32(&mut version1, 4, 1);
    assert_eq!(probe(&version1, &[], len), Some(QCOW2));
    assert_eq!(probe(b"QFI", &[], 3), None);
    assert!(has_disk_suffix("disk.qcow2"));
    assert!(has_disk_suffix("old.qcow"));
    assert!(!has_disk_suffix(".qcow2"));
    let (image, _) = DiskImage::open(Cursor::new(&built.bytes), len, QCOW2).unwrap();
    assert_eq!(image.kind.kind(), "archive/qcow2");
}

/// Synthetic images to corrupt, with the ranges worth corrupting.
fn corruptible() -> Vec<(Vec<u8>, Ranges)> {
    let disk = mbr_disk();
    [
        Qcow2::default(),
        Qcow2 {
            compress: Some(deflate),
            cluster_bits: 12,
            ..Qcow2::default()
        },
        Qcow2 {
            compress: Some(zstd),
            compression_type: 1,
            cluster_bits: 12,
            ..Qcow2::default()
        },
        Qcow2 {
            extended_l2: true,
            cluster_bits: 14,
            zero_flag: true,
            ..Qcow2::default()
        },
    ]
    .iter()
    .map(|options| {
        let built = options.build(&disk.bytes);
        let mut ranges = vec![(0, 112), (built.l1, built.l1_entries * 8)];
        ranges.extend(built.l2.iter().map(|&table| (table, 256)));
        ranges.extend(built.data.iter().take(8).map(|&data| (data, 64)));
        (built.bytes, ranges)
    })
    .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn corrupted_qcow2_images_never_panic(
        index in 0_usize..4,
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let images = corruptible();
        let (bytes, ranges) = &images[index];
        let mut bytes = bytes.clone();
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            bytes[start + at.index(len)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes, QCOW2);
    }

    #[test]
    fn random_qcow2_headers_never_panic(
        version in 2_u32..4,
        cluster_bits in 0_u32..24,
        size in prop::sample::select(vec![0_u64, 1, 1 << 20, 1 << 40, u64::MAX]),
        fields in prop::collection::vec((0_usize..1024, any::<u64>()), 0..12),
        tail in prop::collection::vec(any::<u8>(), 0..8192),
    ) {
        let mut bytes = qcow2_header(version, cluster_bits.clamp(9, 12), size, 64, 4096);
        set_be32(&mut bytes, 20, cluster_bits);
        bytes.resize(1024, 0);
        for (at, value) in fields {
            let at = (at & !7).max(8);
            bytes[at..at + 8].copy_from_slice(&value.to_be_bytes());
        }
        bytes.extend(tail);
        check_bounded(&bytes, QCOW2);
    }
}

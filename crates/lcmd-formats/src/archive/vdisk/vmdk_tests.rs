#![allow(clippy::cast_possible_truncation)]

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use proptest::prelude::*;

use super::super::tests::{Counting, check_bounded, files, mbr_disk, message, open, zlib};
use super::super::vm_builder::{self as builder, BuiltVmdk, VmdkOptions};
use super::super::{
    ContainerKind, Disk, DiskError, DiskImage, Siblings, open_disk, open_disk_with, probe,
};
use super::{DEVICE_MESSAGE, ExtentKind, MAX_EXTENTS, SPLIT_IN_ARCHIVE_MESSAGE, parse_descriptor};

const KIND: ContainerKind = ContainerKind::VMDK;

fn read_disk(disk: &Disk, image: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    disk.reader(Cursor::new(image)).read_to_end(&mut out)?;
    Ok(out)
}

fn logical(image: &[u8]) -> Vec<u8> {
    let disk = open_disk(&mut Cursor::new(image), image.len() as u64, KIND).unwrap();
    read_disk(&disk, image).unwrap()
}

fn error(result: Result<Disk, DiskError>) -> String {
    match result {
        Ok(disk) => panic!("opened a disk of {} bytes", disk.size),
        Err(error) => error.to_string(),
    }
}

fn sparse(disk: &[u8]) -> BuiltVmdk {
    builder::vmdk_sparse(
        disk,
        &VmdkOptions {
            gt_entries: 64,
            ..VmdkOptions::default()
        },
    )
}

fn stream(disk: &[u8]) -> BuiltVmdk {
    builder::vmdk_sparse(
        disk,
        &VmdkOptions {
            grain: 16,
            gt_entries: 64,
            version: 3,
            compress: Some(&zlib),
            ..VmdkOptions::default()
        },
    )
}

#[test]
fn sparse_and_stream_optimized_extents_read_like_the_raw_disk() {
    let disk = mbr_disk().bytes;
    let descriptor = builder::vmdk_descriptor(
        "monolithicSparse",
        "ffffffff",
        &["RW 9999 SPARSE \"renamed.vmdk\""],
    );
    for (name, built) in [
        ("sparse", sparse(&disk)),
        (
            "large grains, zero grains, embedded descriptor",
            builder::vmdk_sparse(
                &disk,
                &VmdkOptions {
                    grain: 128,
                    version: 2,
                    zero_grains: true,
                    descriptor: Some(&descriptor),
                    ..VmdkOptions::default()
                },
            ),
        ),
        ("stream", stream(&disk)),
    ] {
        let bytes = &built.bytes;
        assert_eq!(probe(&bytes[..1024], &[], bytes.len() as u64), Some(KIND));
        assert_eq!(logical(bytes), disk, "{name}");
        assert_eq!(open(bytes, KIND).unwrap().volumes.len(), 4);
        assert_eq!(files(bytes, KIND, 0)[1].1, b"hello", "{name}");
    }
}

fn write(dir: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(dir.join(name), bytes).unwrap();
}

fn open_in(dir: &Path, descriptor: &str) -> Result<Disk, DiskError> {
    write(dir, "disk.vmdk", descriptor.as_bytes());
    let siblings = Siblings::of(&dir.join("disk.vmdk")).unwrap();
    open_disk_with(
        &mut Cursor::new(descriptor.as_bytes()),
        descriptor.len() as u64,
        KIND,
        Some(&siblings),
    )
}

#[test]
fn descriptors_join_flat_sparse_and_zero_extents_from_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let disk = mbr_disk().bytes;
    let sectors = disk.len() / 512;
    // Split in four: flat (at an offset in its file), zero (before the first
    // partition), sparse, flat again.
    let cut = [0, 100, 108, 3000, sectors];
    let part = |n: usize| &disk[cut[n] * 512..cut[n + 1] * 512];
    let mut first = vec![0xEE; 4096];
    first.extend_from_slice(part(0));
    write(dir.path(), "disk-f001.vmdk", &first);
    assert!(part(1).iter().all(|byte| *byte == 0));
    write(dir.path(), "disk-s003.vmdk", &sparse(part(2)).bytes);
    write(dir.path(), "disk-f004.vmdk", part(3));
    let descriptor = builder::vmdk_descriptor(
        "custom",
        "ffffffff",
        &[
            &format!("RW {} FLAT \"disk-f001.vmdk\" 8", cut[1]),
            &format!("RW {} ZERO", cut[2] - cut[1]),
            &format!("RDONLY {} SPARSE \"disk-s003.vmdk\"", cut[3] - cut[2]),
            &format!("RW {} VMFS \"disk-f004.vmdk\"", cut[4] - cut[3]),
        ],
    );
    assert_eq!(
        probe(descriptor.as_bytes(), &[], descriptor.len() as u64),
        Some(KIND)
    );
    let opened = open_in(dir.path(), &descriptor).unwrap();
    assert_eq!(opened.size, disk.len() as u64);
    assert_eq!(read_disk(&opened, descriptor.as_bytes()).unwrap(), disk);
    // NOACCESS extents read as zeros, without their file.
    let descriptor = builder::vmdk_descriptor(
        "custom",
        "ffffffff",
        &["NOACCESS 16 FLAT \"missing.vmdk\" 0"],
    );
    let opened = open_in(dir.path(), &descriptor).unwrap();
    assert_eq!(read_disk(&opened, b"").unwrap(), vec![0; 16 * 512]);
}

#[test]
fn split_images_inside_archives_and_missing_extents_are_refused() {
    let descriptor = builder::vmdk_descriptor(
        "monolithicFlat",
        "ffffffff",
        &["RW 16 FLAT \"disk-flat.vmdk\" 0"],
    );
    let bytes = descriptor.as_bytes();
    assert_eq!(
        error(open_disk(&mut Cursor::new(bytes), bytes.len() as u64, KIND)),
        SPLIT_IN_ARCHIVE_MESSAGE
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        error(open_in(dir.path(), &descriptor)),
        "the VMDK extent file disk-flat.vmdk cannot be opened"
    );
    // A flat file shorter than its extent, a sparse one with less capacity.
    write(dir.path(), "disk-flat.vmdk", &[0; 4096]);
    assert_eq!(
        error(open_in(dir.path(), &descriptor)),
        "a VMDK extent lies outside its file"
    );
    write(dir.path(), "disk-s001.vmdk", &sparse(&[1; 4096]).bytes);
    let descriptor = builder::vmdk_descriptor(
        "twoGbMaxExtentSparse",
        "ffffffff",
        &["RW 16 SPARSE \"disk-s001.vmdk\""],
    );
    assert_eq!(
        error(open_in(dir.path(), &descriptor)),
        "a VMDK extent is smaller than its descriptor says"
    );
}

#[test]
fn descriptors_are_parsed_defensively() {
    let one = |extent: &str| builder::vmdk_descriptor("custom", "ffffffff", &[extent]);
    let outside = "a VMDK extent refers to a file outside the folder of the image";
    for name in [
        "../x.vmdk",
        "/etc/passwd",
        "sub/x.vmdk",
        "C:x.vmdk",
        "a\\b.vmdk",
        "",
        "..",
    ] {
        let text = one(&format!("RW 16 FLAT \"{name}\" 0"));
        assert_eq!(
            parse_descriptor(text.as_bytes()).unwrap_err().to_string(),
            outside,
            "{name:?}"
        );
    }
    let cases = [
        (one("RW 16 VMFSRDM \"a.vmdk\""), DEVICE_MESSAGE),
        (one("RW 16 WEIRD \"a.vmdk\""), "unknown VMDK extent type"),
        (
            one("RW many FLAT \"a.vmdk\""),
            "a VMDK extent line is damaged",
        ),
        (one("RW 16 FLAT \"a.vmdk"), "a VMDK extent line is damaged"),
        (
            one("RW 16 FLAT \"a.vmdk\" x"),
            "a VMDK extent line is damaged",
        ),
        (
            builder::vmdk_descriptor("vmfsRawDeviceMap", "ffffffff", &[]),
            DEVICE_MESSAGE,
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(
            parse_descriptor(text.as_bytes()).unwrap_err().to_string(),
            expected,
            "{text}"
        );
    }
    // ESXi snapshot extents and descriptors parse (vmdk_esx.rs reads them).
    for (line, kind) in [
        ("RW 16 SESPARSE \"a.vmdk\"", ExtentKind::SeSparse),
        ("RW 16 VMFSSPARSE \"a.vmdk\"", ExtentKind::VmfsSparse),
    ] {
        assert_eq!(
            parse_descriptor(one(line).as_bytes()).unwrap().extents[0].kind,
            kind
        );
    }
    for create_type in ["seSparse", "vmfsSparse"] {
        let text = builder::vmdk_descriptor(create_type, "ffffffff", &[]);
        assert_eq!(
            parse_descriptor(text.as_bytes()).unwrap().create_type,
            create_type
        );
    }
    let too_many: Vec<String> = (0..=MAX_EXTENTS).map(|_| "RW 1 ZERO".to_owned()).collect();
    let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
    let text = builder::vmdk_descriptor("custom", "ffffffff", &too_many);
    assert_eq!(
        parse_descriptor(text.as_bytes()).unwrap_err().to_string(),
        "the VMDK descriptor lists too many extents"
    );
    assert_eq!(
        parse_descriptor(&[0xFF, 0xFE, b'#'])
            .unwrap_err()
            .to_string(),
        "the VMDK descriptor is not text"
    );
    // Unknown lines are ignored; names may hold spaces.
    let parsed = parse_descriptor(
        b"# Disk DescriptorFile\nfoo bar\nddb.x = \"1\"\nRW 8 FLAT \"my disk.vmdk\" 2 extra\n",
    )
    .unwrap();
    assert_eq!(parsed.extents[0].file, "my disk.vmdk");
    assert_eq!(parsed.extents[0].offset, 2);
    // Sizes: zero sectors, overflowing sums.
    let dir = tempfile::tempdir().unwrap();
    let zero = one("RW 0 ZERO");
    assert_eq!(
        error(open_in(dir.path(), &zero)),
        "a VMDK extent has a bad size"
    );
    let huge = format!("{}", u64::MAX / 512);
    let overflow = builder::vmdk_descriptor(
        "custom",
        "ffffffff",
        &[&format!("RW {huge} ZERO"), &format!("RW {huge} ZERO")],
    );
    assert_eq!(
        error(open_in(dir.path(), &overflow)),
        "the VMDK disk is too large"
    );
    let wide = one(&format!("RW {} ZERO", u64::MAX));
    assert_eq!(
        error(open_in(dir.path(), &wide)),
        "a VMDK extent has a bad size"
    );
    let empty = builder::vmdk_descriptor("custom", "ffffffff", &[]);
    assert_eq!(
        error(open_in(dir.path(), &empty)),
        "the VMDK descriptor lists no extents"
    );
}

#[test]
fn delta_links_in_embedded_descriptors_need_their_parent() {
    let descriptor = builder::vmdk_descriptor(
        "monolithicSparse",
        "1234abcd",
        &["RW 16 SPARSE \"child.vmdk\""],
    );
    let built = builder::vmdk_sparse(
        &[0; 8192],
        &VmdkOptions {
            descriptor: Some(&descriptor),
            ..VmdkOptions::default()
        },
    );
    // Opened without its chain (inside an archive, say): the parent is
    // missing.
    assert!(
        message(open(&built.bytes, KIND)).contains("parent image"),
        "{}",
        message(open(&built.bytes, KIND))
    );
}

fn set32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn malformed_sparse_extents_fail() {
    let disk = mbr_disk().bytes;
    let built = sparse(&disk);
    let len = built.bytes.len() as u32;
    let open_error = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = built.bytes.clone();
        edit(&mut bytes);
        message(open(&bytes, KIND))
    };
    assert_eq!(
        open_error(&|bytes| bytes[20] = 3),
        "unsupported VMDK grain size"
    );
    assert_eq!(
        open_error(&|bytes| bytes[23] = 1),
        "unsupported VMDK grain size"
    );
    assert_eq!(
        open_error(&|bytes| set32(bytes, 44, 0)),
        "unsupported VMDK grain table size"
    );
    assert_eq!(
        open_error(&|bytes| bytes[4] = 4),
        "unsupported VMDK version"
    );
    assert_eq!(
        open_error(&|bytes| bytes[75] = b'\n'),
        "the VMDK image was damaged by a text-mode file transfer"
    );
    // A grain table past the end of the file.
    let gd = built.gd;
    assert_eq!(
        open_error(&|bytes| set32(bytes, gd, len / 512)),
        "a VMDK grain table lies outside the image"
    );
    assert_eq!(
        open_error(&|bytes| bytes[56..64].copy_from_slice(&u64::from(len).to_le_bytes())),
        "the VMDK grain directory lies outside the image"
    );
    assert_eq!(
        open_error(&|bytes| bytes[12..20].copy_from_slice(&(u64::MAX / 4).to_le_bytes())),
        "the VMDK disk is too large"
    );
    // A grain past the end of the file fails when it is read.
    let gt = built.gts[0];
    let mut bytes = built.bytes.clone();
    set32(&mut bytes, gt, len / 512 - 1);
    let disk = open_disk(&mut Cursor::new(&bytes), bytes.len() as u64, KIND).unwrap();
    assert_eq!(
        read_disk(&disk, &bytes).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn malformed_stream_optimized_extents_fail() {
    let disk = mbr_disk().bytes;
    let built = stream(&disk);
    let len = built.bytes.len();
    // The footer is needed.
    let mut bytes = built.bytes.clone();
    bytes[built.footer] = b'X';
    assert_eq!(message(open(&bytes, KIND)), "the VMDK footer is damaged");
    let mut bytes = built.bytes.clone();
    bytes[built.footer + 56..built.footer + 64].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(message(open(&bytes, KIND)), "the VMDK footer is damaged");
    // A compressed grain whose size reaches past the end of the file.
    let (_, at) = built.grains[0];
    let mut bytes = built.bytes.clone();
    set32(&mut bytes, at + 8, len as u32);
    let opened = open_disk(&mut Cursor::new(&bytes), len as u64, KIND).unwrap();
    assert_eq!(
        read_disk(&opened, &bytes).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    // A damaged compressed grain.
    let mut bytes = built.bytes.clone();
    bytes[at + 14..at + 30].fill(0x55);
    let opened = open_disk(&mut Cursor::new(&bytes), len as u64, KIND).unwrap();
    assert!(read_disk(&opened, &bytes).is_err());
}

#[test]
fn huge_sparse_vmdk_images_open_reading_only_their_metadata() {
    let size = 100_u64 << 30;
    let built = builder::vmdk_sparse(
        &[],
        &VmdkOptions {
            grain: 128,
            capacity: size / 512,
            ..VmdkOptions::default()
        },
    );
    let bytes = built.bytes;
    assert!(bytes.len() < 4 << 20);
    let mut counting = Counting::new(&bytes);
    let disk = open_disk(&mut counting, bytes.len() as u64, KIND).unwrap();
    assert_eq!(disk.size, size);
    assert!(counting.read <= bytes.len() as u64, "{}", counting.read);
    let mut reader = disk.reader(Counting::new(&bytes));
    reader.seek(SeekFrom::Start(size / 2)).unwrap();
    let mut buffer = [0xAA; 4096];
    reader.read_exact(&mut buffer).unwrap();
    assert!(buffer.iter().all(|byte| *byte == 0));
    // A grain table that exists is read once, then cached.
    let image = DiskImage::open(Cursor::new(&bytes), bytes.len() as u64, KIND)
        .unwrap()
        .0;
    assert_eq!(
        image.volumes[0].unreadable.as_deref(),
        Some("the disk has no partition table and no file system that can be read")
    );
}

/// An image and the ranges worth corrupting in it: (offset, length).
type Fixture = (Vec<u8>, Vec<(usize, usize)>);

fn fixtures() -> Vec<Fixture> {
    static FIXTURES: std::sync::OnceLock<Vec<Fixture>> = std::sync::OnceLock::new();
    FIXTURES.get_or_init(build_fixtures).clone()
}

fn build_fixtures() -> Vec<Fixture> {
    let disk = mbr_disk().bytes;
    [sparse(&disk), stream(&disk)]
        .into_iter()
        .map(|built| {
            let mut ranges = vec![(0, 96), (built.gd, 64)];
            ranges.extend(built.gts.iter().map(|&gt| (gt, 256)));
            ranges.extend(built.grains.iter().take(8).map(|&(_, at)| (at, 64)));
            if built.footer != 0 {
                ranges.push((built.footer, 96));
            }
            (built.bytes, ranges)
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn corrupted_vmdk_images_never_panic(
        index in 0_usize..2,
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let (mut bytes, ranges) = fixtures().swap_remove(index);
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            bytes[start + at.index(len)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes, KIND);
    }

    #[test]
    fn random_descriptors_never_panic(
        lines in prop::collection::vec(
            prop::sample::select(vec![
                "RW", "RDONLY", "NOACCESS", "FLAT", "SPARSE", "ZERO", "VMFS", "\"a.vmdk\"",
                "\"../b\"", "\"", "18446744073709551615", "16", "0", "createType=", "parentCID=",
                "ffffffff", "=", " ", "\n", "#",
            ]),
            0..64,
        ),
    ) {
        let mut text = String::from("# Disk DescriptorFile\n");
        text.extend(lines);
        let _ = parse_descriptor(text.as_bytes());
        let dir = tempfile::tempdir().unwrap();
        if let Ok(disk) = open_in(dir.path(), &text) {
            let mut reader = disk.reader(Cursor::new(text.as_bytes()));
            let _ = reader.read(&mut [0; 4096]);
        }
    }
}

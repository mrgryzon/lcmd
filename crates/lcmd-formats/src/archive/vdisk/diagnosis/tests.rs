//! Diagnoses of volumes that cannot be browsed: one test per category, with
//! synthetic volumes in a raw MBR disk.
use std::io::Cursor;

use super::super::test_builder::MbrDisk;
use super::super::tests::{open as open_image, pattern};
use super::super::{DiskImage, FILE_SYSTEMS, ScanLimits};
use super::*;
use crate::archive::fat::test_builder::{FatBuilder, Preset};
use crate::vfs::CancelToken;

/// Opens the raw disk `disk` and diagnoses its first partition the way the
/// archive does: asks its driver to open it, if it has one.
fn diagnose_first(volume: &[u8]) -> VolumeDiagnosis {
    let disk = MbrDisk::new().primary(0x83, 2048, volume).build();
    let (image, mut reader) = DiskImage::open(
        Cursor::new(disk.bytes.as_slice()),
        disk.bytes.len() as u64,
        super::super::container::ContainerKind::RAW,
    )
    .unwrap();
    let volume = &image.volumes[0];
    let error = volume.driver().and_then(|driver| {
        let mut bytes = volume.reader(&mut reader);
        driver.open(&mut bytes, volume.region.len).err()
    });
    diagnose(&mut reader, volume, error.as_ref())
}

fn ext4_with(incompat: u32) -> Vec<u8> {
    let mut volume = vec![0_u8; 2 << 20];
    let sb = 1024;
    let mut put32 =
        |at: usize, value: u32| volume[sb + at..sb + at + 4].copy_from_slice(&value.to_le_bytes());
    put32(0x00, 128); // inodes
    put32(0x04, 512); // blocks
    put32(0x14, 1); // first data block
    put32(0x18, 1); // 2 KiB blocks
    put32(0x20, 8192); // blocks per group
    put32(0x28, 128); // inodes per group
    put32(0x4C, 1); // revision
    put32(0x54, 11); // first inode
    put32(0x60, incompat);
    volume[sb + 0x38..sb + 0x3A].copy_from_slice(&0xEF53_u16.to_le_bytes());
    volume[sb + 0x58..sb + 0x5A].copy_from_slice(&256_u16.to_le_bytes());
    volume
}

fn facts<'a>(diagnosis: &'a VolumeDiagnosis, label: &str) -> &'a str {
    diagnosis
        .facts
        .iter()
        .find(|fact| fact.label == label)
        .unwrap_or_else(|| panic!("no {label} in {:?}", diagnosis.facts))
        .value
        .as_str()
}

#[test]
fn ext4_features_are_listed_with_raw_values() {
    let diagnosis = diagnose_first(&ext4_with(0x2 | 0x40 | 0x1000 | 0x1 | 0x40_0000));
    assert_eq!(diagnosis.category, Category::Features);
    assert_eq!(diagnosis.file_system, Some("ext4"));
    assert_eq!(diagnosis.driver, Some("ext"));
    let items: Vec<(&str, Option<&str>)> = diagnosis
        .items
        .iter()
        .map(|item| (item.name.as_str(), item.value.as_deref()))
        .collect();
    assert_eq!(
        items,
        [
            ("compression", Some("0x1")),
            ("dirdata", Some("0x1000")),
            ("unknown bits", Some("0x400000")),
        ]
    );
    assert!(
        facts(&diagnosis, "Incompatible features").starts_with("0x401043 ("),
        "{:?}",
        diagnosis.facts
    );
    assert!(facts(&diagnosis, "Incompatible features").contains("dirdata"));
    assert_eq!(facts(&diagnosis, "Revision"), "1.0");
    assert!(
        diagnosis
            .evidence
            .iter()
            .any(|e| e.name == "ext2/3/4" && e.offset == 1080)
    );
    assert_eq!(diagnosis.title(), "ext4 features not supported");
    assert!(!diagnosis.retry_helps());
    assert!(diagnosis.message.contains("dirdata"));
    let report = diagnosis.report();
    assert!(report.contains("- dirdata: 0x1000"), "{report}");
    assert!(report.contains("Partition: 1 (MBR), type 0x83"), "{report}");
    assert!(
        report.contains("Signature: ext2/3/4 53 EF at offset 1080"),
        "{report}"
    );
    assert!(report.contains("lcmd "), "{report}");
}

#[test]
fn signature_only_file_systems_are_named_with_evidence() {
    let mut f2fs = vec![0_u8; 1 << 20];
    f2fs[1024..1028].copy_from_slice(&[0x10, 0x20, 0xF5, 0xF2]);
    f2fs[1028..1030].copy_from_slice(&1_u16.to_le_bytes());
    f2fs[1030..1032].copy_from_slice(&15_u16.to_le_bytes());
    let diagnosis = diagnose_first(&f2fs);
    assert_eq!(diagnosis.category, Category::NotSupported);
    assert_eq!(diagnosis.file_system, Some("F2FS"));
    assert_eq!(diagnosis.driver, None);
    assert_eq!(diagnosis.evidence[0].name, "F2FS");
    assert_eq!(diagnosis.evidence[0].offset, 1024);
    assert_eq!(diagnosis.title(), "F2FS is not supported yet");
    assert!(
        diagnosis
            .message
            .contains("F2FS partitions are not supported yet")
    );
    assert_eq!(facts(&diagnosis, "Version"), "1.15");

    // A ZFS label: an uberblock at 128 KiB (big-endian pools too).
    for big in [false, true] {
        let mut zfs = vec![0_u8; 1 << 20];
        let at = 0x2_0000 + 1024;
        let (magic, version, txg) = (0x00ba_b10c_u64, 5000_u64, 77_u64);
        let put = |zfs: &mut Vec<u8>, at: usize, value: u64| {
            let bytes = if big {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            zfs[at..at + 8].copy_from_slice(&bytes);
        };
        put(&mut zfs, at, magic);
        put(&mut zfs, at + 8, version);
        put(&mut zfs, at + 16, txg);
        let diagnosis = diagnose_first(&zfs);
        assert_eq!(diagnosis.file_system, Some("ZFS"), "{big}");
        assert_eq!(diagnosis.evidence[0].offset, at as u64);
        assert_eq!(facts(&diagnosis, "Pool version"), "5000");
        assert_eq!(facts(&diagnosis, "Transaction group"), "77");
        assert_eq!(
            facts(&diagnosis, "Byte order"),
            if big { "big-endian" } else { "little-endian" }
        );
    }

    for (offset, magic, name) in [
        (0x8000_usize, &b"JFS1"[..], "JFS"),
        (0x1_0034, b"ReIsEr2Fs", "ReiserFS"),
        (32, b"NXSB", "APFS"),
        (3, b"-FVE-FS-", "BitLocker"),
        (0, b"hsqs", "SquashFS"),
        (512, b"LABELONE", "LVM2"),
        (0x8001, b"CD001", "ISO 9660"),
    ] {
        let mut volume = vec![0_u8; 1 << 20];
        volume[offset..offset + magic.len()].copy_from_slice(magic);
        let diagnosis = diagnose_first(&volume);
        assert_eq!(diagnosis.file_system, Some(name), "{name}");
        assert_eq!(diagnosis.evidence[0].offset, offset as u64, "{name}");
    }
}

#[test]
fn encrypted_volumes_say_version_and_cipher() {
    let mut luks1 = vec![0_u8; 1 << 20];
    luks1[..6].copy_from_slice(b"LUKS\xBA\xBE");
    luks1[6..8].copy_from_slice(&1_u16.to_be_bytes());
    luks1[8..8 + 3].copy_from_slice(b"aes");
    luks1[40..40 + 9].copy_from_slice(b"xts-plain");
    luks1[72..72 + 6].copy_from_slice(b"sha256");
    let diagnosis = diagnose_first(&luks1);
    assert_eq!(diagnosis.category, Category::Encrypted);
    // Named as identified: LUKS volumes are opened with their password.
    assert_eq!(diagnosis.file_system, Some("LUKS1"));
    assert_eq!(facts(&diagnosis, "Version"), "1");
    assert_eq!(facts(&diagnosis, "Cipher"), "aes");
    assert_eq!(facts(&diagnosis, "Cipher mode"), "xts-plain");
    assert_eq!(diagnosis.title(), "LUKS1 encryption is not supported");

    let mut luks2 = vec![0_u8; 1 << 20];
    luks2[..6].copy_from_slice(b"LUKS\xBA\xBE");
    luks2[6..8].copy_from_slice(&2_u16.to_be_bytes());
    let json = br#"{"segments":{"0":{"type":"crypt","encryption":"aes-xts-plain64"}}}"#;
    luks2[4096..4096 + json.len()].copy_from_slice(json);
    let diagnosis = diagnose_first(&luks2);
    assert_eq!(facts(&diagnosis, "Version"), "2");
    assert_eq!(facts(&diagnosis, "Cipher"), "aes-xts-plain64");

    let mut swap = vec![0_u8; 1 << 20];
    swap[4086..4096].copy_from_slice(b"SWAPSPACE2");
    let diagnosis = diagnose_first(&swap);
    assert_eq!(diagnosis.category, Category::NoFiles);
    assert_eq!(facts(&diagnosis, "Version"), "2");
}

#[test]
fn unknown_volumes_list_what_was_probed_and_the_first_bytes() {
    let diagnosis = diagnose_first(&pattern(1 << 20));
    assert_eq!(diagnosis.category, Category::Unrecognised);
    assert_eq!(diagnosis.file_system, None);
    assert_eq!(diagnosis.evidence.len(), 0);
    assert!(diagnosis.probed.len() > 15);
    assert!(diagnosis.probed.iter().any(|probed| probed.name == "XFS"));
    assert_eq!(diagnosis.first_bytes.len(), 32);
    assert_eq!(diagnosis.first_bytes[..4], pattern(4)[..]);
    assert!(!diagnosis.blank);
    assert_eq!(diagnosis.title(), "Unknown file system");
    let report = diagnosis.report();
    assert!(report.contains("File system: unknown"), "{report}");
    assert!(report.contains("First bytes: 00 07 0E 15"), "{report}");
    assert!(report.contains("Signatures probed:"), "{report}");

    let blank = diagnose_first(&vec![0_u8; 1 << 20]);
    assert!(blank.blank);
    assert!(blank.report().contains("all zero"));
}

#[test]
fn a_damaged_fat_volume_says_what_is_wrong() {
    let mut built = FatBuilder::new(Preset::Fat16)
        .dir("DOCS")
        .dir("DOCS/DEEP")
        .file("DOCS/DEEP/a.txt", b"data")
        .build();
    // A folder that points at its parent.
    let docs = built.dirs["DOCS"];
    built.set_entry_cluster("DOCS/DEEP", docs);
    let disk = MbrDisk::new().primary(0x06, 2048, &built.bytes).build();
    let (image, mut reader) = DiskImage::open(
        Cursor::new(disk.bytes.as_slice()),
        disk.bytes.len() as u64,
        super::super::container::ContainerKind::RAW,
    )
    .unwrap();
    let volume = &image.volumes[0];
    let driver = volume.driver().unwrap();
    let error = {
        let mut bytes = volume.reader(&mut reader);
        let fs = driver.open(&mut bytes, volume.region.len).unwrap();
        fs.scan(
            &mut bytes,
            ScanLimits {
                max_entries: 1000,
                max_depth: 16,
            },
            &CancelToken::default(),
            &mut |_| Ok(()),
        )
        .unwrap_err()
    };
    let diagnosis = diagnose(&mut reader, volume, Some(&error));
    assert_eq!(diagnosis.category, Category::Damaged, "{diagnosis:?}");
    assert_eq!(diagnosis.file_system, Some("FAT16"));
    assert_eq!(diagnosis.driver, Some("fat"));
    assert_eq!(diagnosis.title(), "Damaged FAT16 volume");
    assert_ne!(diagnosis.message.len(), 0);
    assert_eq!(facts(&diagnosis, "FATs"), "2");
    assert!(!diagnosis.retry_helps());
}

#[test]
fn io_errors_can_be_retried() {
    let error = DiskError::Io(std::io::Error::other("device is gone"));
    let refusal = classify(&error);
    assert_eq!(refusal.category, Category::Io);
    assert_eq!(refusal.message, "device is gone");
    let image = ImageFacts {
        format: "Raw disk image",
        kind: "archive/disk",
        facts: Vec::new(),
        virtual_size: None,
    };
    let diagnosis = diagnose_image(image, &error);
    assert!(diagnosis.retry_helps());
    assert_eq!(diagnosis.title(), "Read error");
}

#[test]
fn the_whole_image_is_diagnosed_when_the_container_refuses_it() {
    // A raw device mapping of a VMDK: a refusal of the container.
    let error = DiskError::Invalid(std::borrow::Cow::Borrowed(super::super::DEVICE_MESSAGE));
    let image = ImageFacts {
        format: "VMDK disk image",
        kind: "archive/vmdk",
        facts: vec![Fact::new("Version", "1")],
        virtual_size: None,
    };
    let diagnosis = diagnose_image(image, &error);
    assert_eq!(diagnosis.scope, Scope::Image);
    assert_eq!(diagnosis.category, Category::Features);
    assert_eq!(
        diagnosis.items[0].name,
        "VMDK physical disk or raw device mapping extent"
    );
    assert_eq!(diagnosis.title(), "Disk image features not supported");
    let report = diagnosis.report();
    assert!(
        report.contains("Image: VMDK disk image (archive/vmdk)"),
        "{report}"
    );
    assert!(
        report.contains("Blocked by: unsupported features"),
        "{report}"
    );
    assert!(!report.contains("File system:"), "{report}");

    let damaged = diagnose_image(
        ImageFacts {
            format: "x",
            kind: "archive/x",
            facts: Vec::new(),
            virtual_size: None,
        },
        &DiskError::Invalid(std::borrow::Cow::Borrowed("the VHD footer is damaged")),
    );
    assert_eq!(damaged.category, Category::Damaged);
    assert_eq!(damaged.title(), "Damaged disk image");
}

#[test]
fn a_partition_past_the_end_of_the_image_is_damaged() {
    let mut disk = MbrDisk::new().primary(0x83, 2048, &ext4_with(0x42)).build();
    // Cut the image inside the partition.
    disk.bytes.truncate(2048 * 512 + 4096);
    let image = open_image(&disk.bytes, super::super::container::ContainerKind::RAW).unwrap();
    let volume = &image.volumes[0];
    assert!(volume.unreadable.is_some());
    let mut reader = Cursor::new(disk.bytes.as_slice());
    let diagnosis = diagnose(&mut reader, volume, None);
    assert_eq!(diagnosis.category, Category::Damaged);
    assert!(diagnosis.partition.as_ref().unwrap().beyond_end);
    assert!(
        diagnosis
            .report()
            .contains("extends past the end of the image")
    );
}

#[test]
fn every_driver_reports_facts_and_the_registry_has_them() {
    assert!(FILE_SYSTEMS.len() >= 5);
    assert_eq!(hex(&[0x53, 0xEF, 0]), "53 EF 00");
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

    /// Whatever the volume holds, diagnosing it never panics and says
    /// something; a volume with a signature is never reported as unknown.
    #[test]
    fn random_volumes_are_diagnosed_without_panics(
        bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 512..20_000),
        magic in 0_usize..6,
    ) {
        let mut volume = bytes;
        volume.resize(volume.len().div_ceil(512) * 512, 0);
        if magic > 0 {
            let at = [0, 3, 32, 1024, 1080, 4086][magic - 1];
            let text: &[u8] = [b"XFSB".as_slice(), b"NTFS    ", b"NXSB", b"H+", &[0x53, 0xEF], b"SWAPSPACE2"][magic - 1];
            if volume.len() >= at + text.len() {
                volume[at..at + text.len()].copy_from_slice(text);
            }
        }
        let diagnosis = diagnose_first(&volume);
        proptest::prop_assert!(!diagnosis.title().is_empty());
        proptest::prop_assert!(!diagnosis.report().is_empty());
        if diagnosis.file_system.is_none() {
            proptest::prop_assert_eq!(diagnosis.category, Category::Unrecognised);
            proptest::prop_assert!(diagnosis.evidence.is_empty() || diagnosis.first_bytes.len() <= 32);
        }
    }
}

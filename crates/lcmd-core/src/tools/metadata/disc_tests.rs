//! Disc and disk image metadata: the summaries of the fixtures made with real
//! tools, images that cannot be opened, cancellation and robustness against
//! damaged images (unit tests let panics through, so a panic of a reader fails
//! them).
use std::io::Cursor;
use std::path::Path;

use crate::CancelToken;
use crate::vfs::archive::iso::test_builder::udf_recognition_only;
use crate::vfs::archive::vdisk::test_fixtures::{decompressed, vdisk};

use super::*;

fn limits() -> MetadataLimits {
    MetadataLimits::default()
}

fn describe(bytes: &[u8], name: &str) -> Metadata {
    extract(Cursor::new(bytes), name, &limits())
        .unwrap()
        .unwrap_or_else(|| panic!("no metadata for {name}"))
}

fn text(metadata: &Metadata, key: &str) -> String {
    let field = metadata
        .field(key)
        .unwrap_or_else(|| panic!("no {key} in {metadata:#?}"));
    field.value.display(|bytes| format!("{bytes} B"))
}

fn has(metadata: &Metadata, key: &str) -> bool {
    metadata.field(key).is_some()
}

/// The fixtures of a CUE image next to each other in a folder.
fn cue_folder(files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in files {
        std::fs::write(dir.path().join(name), decompressed("cue", name)).unwrap();
    }
    dir
}

fn describe_path(path: &Path) -> Metadata {
    extract_path(path, &limits()).unwrap().unwrap()
}

#[test]
fn an_iso_image_shows_its_volume_and_root() {
    let bytes = decompressed("cue", "mode1-2048.bin");
    let metadata = describe(&bytes, "disc.iso");
    assert_eq!(metadata.kind, MetadataKind::DiscImage);
    assert_eq!(text(&metadata, "disc.format"), "ISO disc image");
    assert_eq!(text(&metadata, "disc.label"), "LCMD CUE");
    assert_eq!(
        text(&metadata, "disc.features"),
        "ISO 9660, Rock Ridge, Joliet"
    );
    assert_eq!(text(&metadata, "disc.size"), "393216 B");
    assert!(has(&metadata, "disc.created"));
    let contents = metadata.group("Contents").unwrap();
    assert_eq!(text(&metadata, "contents.0"), "docs");
    assert_eq!(contents.fields[0].label, "Folder");
    assert_eq!(text(&metadata, "contents.1"), "README.TXT – 23 B");
}

#[test]
fn an_image_is_found_by_content_whatever_its_name() {
    let bytes = decompressed("cue", "mode1-2048.bin");
    for name in ["disc.iso", "disc.img", "noext", "disc.dat"] {
        let metadata = describe(&bytes, name);
        assert_eq!(metadata.kind, MetadataKind::DiscImage, "{name}");
    }
}

#[test]
fn a_udf_image_says_which_standard() {
    let metadata = describe(&udf_recognition_only(), "movie.iso");
    assert_eq!(metadata.kind, MetadataKind::DiscImage);
    assert_eq!(text(&metadata, "disc.format"), "UDF disc image");
    assert!(text(&metadata, "disc.udf").starts_with("NSR02"));
}

#[test]
fn a_damaged_iso_says_why_it_cannot_be_opened() {
    let metadata = describe(&vec![0x41; 5000], "broken.iso");
    assert_eq!(metadata.kind, MetadataKind::DiscImage);
    assert!(text(&metadata, "disc.failure").contains("ISO 9660"));
}

#[test]
fn a_cue_sheet_lists_its_tracks_and_volume() {
    let dir = cue_folder(&["mixed.cue", "mixed.bin"]);
    let metadata = describe_path(&dir.path().join("mixed.cue"));
    assert_eq!(text(&metadata, "disc.format"), "CUE disc image");
    assert_eq!(text(&metadata, "disc.title"), "Mixed mode");
    assert_eq!(text(&metadata, "disc.performer"), "lcmd");
    assert_eq!(text(&metadata, "disc.label"), "LCMD CUE");
    let tracks = metadata.group("Tracks").unwrap();
    assert_eq!(tracks.fields.len(), 3);
    assert_eq!(tracks.fields[0].label, "Track 1");
    assert!(text(&metadata, "track.1").starts_with("MODE1/2352 – 0:02."));
    assert!(text(&metadata, "track.2").starts_with("Audio – 0:00.26 – Generator – Sine"));
    assert_eq!(text(&metadata, "contents.1"), "README.TXT – 23 B");
}

#[test]
fn a_cue_sheet_without_its_files_shows_the_tracks_and_the_reason() {
    let dir = cue_folder(&["mixed.cue"]);
    let metadata = describe_path(&dir.path().join("mixed.cue"));
    assert!(text(&metadata, "disc.failure").contains("mixed.bin"));
    assert_eq!(metadata.group("Tracks").unwrap().fields.len(), 3);
    assert!(!has(&metadata, "disc.label"));
}

#[test]
fn a_raw_cd_image_is_described_by_content() {
    let bytes = decompressed("cue", "mode1-2352.bin");
    let metadata = describe(&bytes, "game.bin");
    assert_eq!(text(&metadata, "disc.format"), "Raw CD image");
    assert_eq!(text(&metadata, "disc.label"), "LCMD CUE");
    assert!(text(&metadata, "track.1").starts_with("MODE1/2352"));
}

#[test]
fn a_gpt_qcow2_image_shows_the_container_and_partitions() {
    let metadata = describe(&vdisk("qcow2-gpt.qcow2"), "disk.qcow2");
    assert_eq!(metadata.kind, MetadataKind::DiskImage);
    assert_eq!(text(&metadata, "disk.format"), "QCOW2 disk image");
    assert_eq!(text(&metadata, "disk.version"), "3");
    assert_eq!(text(&metadata, "disk.size"), "4194304 B");
    assert_eq!(text(&metadata, "disk.block"), "65536 B");
    assert_eq!(text(&metadata, "disk.compression"), "Deflate");
    assert_eq!(text(&metadata, "disk.table"), "GPT");
    assert_eq!(text(&metadata, "disk.guid").len(), 36);
    let partitions = metadata.group("Partitions").unwrap();
    assert_eq!(partitions.fields.len(), 1);
    assert_eq!(partitions.fields[0].label, "Partition 1");
    assert_eq!(
        text(&metadata, "partition.1"),
        "primary – FAT12 – “LCMD” – 2097152 B"
    );
    assert!(!has(&metadata, "disk.failure"));
}

#[test]
fn every_container_kind_names_its_variant() {
    let vhd = describe(&vdisk("mbr-fat.vhd"), "d.vhd");
    assert_eq!(text(&vhd, "disk.format"), "VHD disk image");
    assert_eq!(text(&vhd, "disk.variant"), "Dynamic");
    assert_eq!(text(&vhd, "disk.table"), "MBR");
    assert_eq!(text(&vhd, "disk.block"), "2097152 B");
    let vhdx = describe(&vdisk("gpt-fat-dynamic.vhdx"), "d.vhdx");
    assert_eq!(text(&vhdx, "disk.format"), "VHDX disk image");
    assert_eq!(text(&vhdx, "disk.block"), "8388608 B");
    let vmdk = describe(&vdisk("gpt-fat-stream.vmdk"), "d.vmdk");
    assert_eq!(text(&vmdk, "disk.format"), "VMDK disk image");
    assert_eq!(text(&vmdk, "disk.compression"), "Deflate");
    let zstd = describe(&vdisk("qcow2-zstd.qcow2"), "z.qcow2");
    assert_eq!(text(&zstd, "disk.compression"), "Zstandard");
    let v2 = describe(&vdisk("qcow2-v2.qcow2"), "v2.qcow2");
    assert_eq!(text(&v2, "disk.version"), "2");
}

#[test]
fn a_raw_disk_and_a_floppy_have_no_container_details() {
    let raw = describe(&vdisk("qcow2-mbr.img"), "disk.img");
    assert_eq!(text(&raw, "disk.format"), "Raw disk image");
    assert!(!has(&raw, "disk.block"));
    assert!(text(&raw, "partition.1").contains("FAT12"));
}

#[test]
fn a_bare_fat_volume_lists_its_root_without_scanning_the_rest() {
    // The FAT12 volume of the raw disk starts 1 MiB into it.
    let disk = vdisk("qcow2-mbr.img");
    let volume = disk[1 << 20..].to_vec();
    let metadata = describe(&volume, "floppy.img");
    assert_eq!(text(&metadata, "disk.format"), "FAT disk image");
    assert!(text(&metadata, "partition.0").contains("FAT12 – “LCMD”"));
    let contents = metadata.group("Contents").unwrap();
    assert!(contents.fields.iter().any(|field| {
        field
            .value
            .display(|b| b.to_string())
            .starts_with("README.TXT")
    }));
}

#[test]
fn ext4_and_btrfs_partitions_report_used_space() {
    let ext = describe(&vdisk("ext4-gpt.qcow2"), "e.qcow2");
    let line = text(&ext, "partition.1");
    assert!(line.contains("ext4") && line.contains(" used)"), "{line}");
    let btrfs = describe(&vdisk("btrfs-gpt.qcow2"), "b.qcow2");
    let line = text(&btrfs, "partition.1");
    assert!(
        line.contains("Btrfs – “LCMD”") && line.contains(" used)"),
        "{line}"
    );
}

#[test]
fn images_that_cannot_be_opened_say_why() {
    let backing = describe(&vdisk("qcow2-backing.qcow2"), "child.qcow2");
    assert_eq!(backing.kind, MetadataKind::DiskImage);
    assert_eq!(
        text(&backing, "disk.failure"),
        "The parent image qcow2-v3.qcow2 of this differencing image was not found"
    );
    assert!(text(&backing, "disk.flags").contains("backing file"));
    assert!(!has(&backing, "disk.size"));
    // An encrypted image whose LUKS header is cut off.
    let luks = describe(&vdisk("qcow2-luks.qcow2"), "luks.qcow2");
    assert!(text(&luks, "disk.failure").contains("encryption header"));
    assert_eq!(text(&luks, "disk.flags"), "Encrypted (LUKS)");
}

#[test]
fn encrypted_images_are_described_without_a_password() {
    for (name, flags) in [
        ("qcow2-luks-gpt.qcow2", "Encrypted (LUKS)"),
        ("qcow2-aes-gpt.qcow2", "Encrypted (AES, legacy)"),
    ] {
        let metadata = describe(&vdisk(name), name);
        assert_eq!(metadata.kind, MetadataKind::DiskImage);
        assert_eq!(text(&metadata, "disk.format"), "QCOW2 disk image");
        assert_eq!(text(&metadata, "disk.flags"), flags);
        assert_eq!(text(&metadata, "disk.size"), "2097152 B");
        assert_eq!(text(&metadata, "disk.block"), "4096 B");
        assert!(!has(&metadata, "disk.failure"), "{name}");
        assert!(!has(&metadata, "disk.table"), "{name}");
    }
}

/// A VDI image encrypted by `VirtualBox` says so (from the key store in the
/// machine file next to it), without a password; alone, it is a VDI whose
/// disk shows no partition table.
#[test]
fn encrypted_vdi_images_are_described_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("vdi-xts256.vdi");
    std::fs::write(&image, vdisk("vdi-xts256.vdi")).unwrap();
    let alone = describe_path(&image);
    assert_eq!(alone.kind, MetadataKind::DiskImage);
    assert!(!has(&alone, "disk.flags"));
    std::fs::write(dir.path().join("vdi-crypt.vbox"), vdisk("vdi-crypt.vbox")).unwrap();
    let metadata = describe_path(&image);
    assert_eq!(text(&metadata, "disk.format"), "VDI disk image");
    assert_eq!(text(&metadata, "disk.flags"), "Encrypted (AES-XTS-256)");
    assert_eq!(text(&metadata, "disk.size"), "2097152 B");
    assert!(!has(&metadata, "disk.failure"));
    assert!(!has(&metadata, "disk.table"));
}

#[test]
fn partitions_that_cannot_be_opened_list_what_blocks_them() {
    // The fourth partition of the fixture, made to use `dirdata` (Lustre's
    // folder data, which the reader lacks; the features are checked before
    // the superblock checksum).
    let mut disk = vdisk("ext-mbr.img");
    disk[(9 << 20) + 1024 + 0x61] |= 0x10;
    let metadata = describe(&disk, "disk.img");
    let group = metadata.group("Partitions that cannot be opened").unwrap();
    assert_eq!(
        text(&metadata, "diagnosis.4"),
        "ext4 features not supported"
    );
    assert_eq!(group.fields[0].label, "Partition 4");
    assert_eq!(text(&metadata, "diagnosis.4.item.0"), "0x1000");
    assert_eq!(
        metadata.field("diagnosis.4.item.0").unwrap().label,
        "dirdata"
    );
    assert!(group.fields.iter().any(|field| {
        field.label == "Incompatible features"
            && field
                .value
                .display(|b| format!("{b} B"))
                .contains("dirdata")
    }));
    // Browsable partitions are not listed there.
    assert!(!has(&metadata, "diagnosis.1"));
    // A refused image: the cause and the raw value.
    let luks = describe(&vdisk("qcow2-luks.qcow2"), "luks.qcow2");
    assert_eq!(text(&luks, "disk.cause"), "Encrypted disk image");
    assert_eq!(text(&luks, "disk.item.0"), "0x40000");
    assert_eq!(
        luks.field("disk.item.0").unwrap().label,
        "full disk encryption header offset"
    );
    let backing = describe(&vdisk("qcow2-backing.qcow2"), "child.qcow2");
    assert_eq!(text(&backing, "disk.item.0"), "qcow2-v3.qcow2");
}

#[test]
fn a_split_vmdk_without_its_extents_says_which_file_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gpt-fat-2gbflat.vmdk");
    std::fs::write(&path, vdisk("gpt-fat-2gbflat.vmdk")).unwrap();
    let metadata = describe_path(&path);
    assert_eq!(text(&metadata, "disk.variant"), "twoGbMaxExtentFlat");
    assert!(has(&metadata, "disk.failure"));
}

#[test]
fn a_cancelled_extraction_stops_reading() {
    let cancel = CancelToken::default();
    cancel.cancel();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.qcow2");
    std::fs::write(&path, vdisk("qcow2-gpt.qcow2")).unwrap();
    assert!(extract_path_cancellable(&path, &limits(), &cancel).is_err());
}

#[test]
fn ordinary_files_are_not_images() {
    assert!(
        extract(Cursor::new(b"just text\n".to_vec()), "notes.txt", &limits())
            .unwrap()
            .is_some_and(|m| m.kind == MetadataKind::Text)
    );
    assert!(
        extract(
            Cursor::new(
                (0..100_000_u32)
                    .map(|n| u8::try_from(n % 7).unwrap())
                    .collect::<Vec<u8>>()
            ),
            "blob.dat",
            &limits()
        )
        .unwrap()
        .is_none()
    );
}

/// A small deterministic generator for the damage below.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

#[test]
fn damaged_images_never_panic() {
    let images: Vec<(&str, Vec<u8>)> = vec![
        ("a.iso", decompressed("cue", "mode1-2048.bin")),
        ("a.bin", decompressed("cue", "mode1-2352.bin")),
        ("a.qcow2", vdisk("qcow2-gpt.qcow2")),
        ("a.qcow2", vdisk("qcow2-v2.qcow2")),
        ("a.vhd", vdisk("mbr-fat.vhd")),
        ("a.vhdx", vdisk("gpt-fat-dynamic.vhdx")),
        ("a.vmdk", vdisk("gpt-fat-sparse.vmdk")),
        ("a.vmdk", vdisk("gpt-fat-flat.vmdk")),
        ("a.img", vdisk("qcow2-mbr.img")),
        ("a.img", vdisk("ext-mbr.img")),
        ("a.img", vdisk("btrfs-bare.img")),
    ];
    let mut noise = Noise(7);
    for (name, image) in images {
        // Cut off at every kind of place.
        for len in [
            0,
            1,
            100,
            511,
            512,
            513,
            4096,
            32 * 1024,
            40_000,
            image.len() / 2,
        ] {
            let len = len.min(image.len());
            let _ = extract(Cursor::new(image[..len].to_vec()), name, &limits());
        }
        // Bytes changed in the headers and at random places.
        let reach = image.len().min(200_000);
        for round in 0..120 {
            let mut damaged = image.clone();
            for _ in 0..=round % 4 {
                let at = if round % 2 == 0 {
                    usize::try_from(noise.next()).unwrap() % 4096.min(reach)
                } else {
                    usize::try_from(noise.next()).unwrap() % reach
                };
                damaged[at] = u8::try_from(noise.next() % 256).unwrap();
            }
            let _ = extract(Cursor::new(damaged), name, &limits());
        }
    }
}

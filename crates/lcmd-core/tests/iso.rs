//! Read-only browsing of ISO 9660 disc images through `ArchiveVfs`: listing,
//! reading, detection, properties, the read-only conformance checks, the shared
//! safety checks of the index, and UDF images. The images are written at test time
//! by `support/iso_builder.rs`.
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;
#[path = "support/read_only_conformance.rs"]
mod support;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use iso_builder::{DEFAULT_MTIME, IsoBuilder};
use lcmd_core::location::ArchivePath;
use lcmd_core::property::{PropertyValue, keys as standard_keys};
use lcmd_core::vfs::archive::{UdfFormat, is_archive_file, is_archive_name, iso};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{
    ArchivesConfig, CancelToken, Entry, EntryKind, FsKind, Location, ReadOnlyReason, Vfs, VfsError,
};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn names(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect()
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut reader = vfs.open_read(location).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn error_text(result: Result<Vec<Entry>, VfsError>) -> String {
    match result {
        Ok(entries) => panic!("listed {:?}", names(&entries)),
        Err(error) => error.to_string(),
    }
}

fn sample() -> IsoBuilder {
    IsoBuilder::new("Install disc")
        .file("readme.txt", b"read me\n")
        .file_with("bin/tool", b"#!/bin/sh\necho hi\n", 0o755, 1000, 1000)
        .file("docs/manual/Chapter one.txt", b"chapter one")
        .dir("empty")
        .symlink("latest", "docs/manual/Chapter one.txt")
        .symlink("escape", "../../etc/passwd")
        .symlink("absolute", "/etc/hostname")
}

#[test]
fn rock_ridge_images_list_nested_folders_links_and_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(dir.path(), "disc.iso", &sample().build().bytes);
    let vfs = ArchiveVfs::default();
    let container = Location::local(&image);
    let root = list(&vfs, &at(&container, "")).unwrap();
    assert_eq!(
        names(&root),
        [
            "absolute",
            "bin",
            "docs",
            "empty",
            "escape",
            "latest",
            "readme.txt"
        ]
    );
    let by_name = |name: &str| root.iter().find(|e| e.name == name).unwrap().clone();
    assert_eq!(by_name("docs").kind, EntryKind::Dir);
    assert_eq!(
        by_name("latest").kind,
        EntryKind::Symlink {
            target: "docs/manual/Chapter one.txt".into(),
            broken: false,
            to_dir: false,
        }
    );
    // Links that would leave the image are reported as broken, never followed.
    for name in ["escape", "absolute"] {
        assert!(
            matches!(by_name(name).kind, EntryKind::Symlink { broken: true, .. }),
            "{name}"
        );
    }
    // A link to a member of the image reads as that member; the others are
    // never followed.
    assert_eq!(
        read_all(&vfs, &at(&container, "latest")).unwrap(),
        b"chapter one"
    );
    for name in ["escape", "absolute"] {
        let error = read_all(&vfs, &at(&container, name)).unwrap_err();
        assert!(
            error.contains("links inside archives are not followed"),
            "{error}"
        );
    }
    let readme = by_name("readme.txt");
    assert_eq!(readme.size, Some(8));
    assert_eq!(
        readme.modified,
        Some(UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME.unsigned_abs()))
    );
    assert_eq!(
        readme.extra.get(standard_keys::UNIX_MODE),
        Some(&PropertyValue::Mode(0o100_644))
    );
    // Permissions are shown, never applied: the entry itself carries none.
    assert_eq!(readme.attrs.unix_mode, None);
    assert!(readme.attrs.readonly);
    let tool = vfs.stat(&at(&container, "bin/tool")).unwrap();
    assert_eq!(
        tool.extra.get(standard_keys::UNIX_MODE),
        Some(&PropertyValue::Mode(0o100_755))
    );
    assert_eq!(
        tool.extra.get(standard_keys::UNIX_UID),
        Some(&PropertyValue::UInt(1000))
    );
    assert_eq!(
        read_all(&vfs, &at(&container, "docs/manual/Chapter one.txt")).unwrap(),
        b"chapter one"
    );
    assert_eq!(
        names(&list(&vfs, &at(&container, "docs")).unwrap()),
        ["manual"]
    );
    assert_eq!(list(&vfs, &at(&container, "empty")).unwrap().len(), 0);
    assert_eq!(
        vfs.volume_label(&container, &CancelToken::default())
            .unwrap()
            .as_deref(),
        Some("Install disc")
    );
    let info = vfs.info(&at(&container, ""));
    assert_eq!(info.kind, FsKind::from_static("archive/iso"));
    assert_eq!(info.label, "ISO disc image");
    assert_eq!(info.read_only, Some(ReadOnlyReason::Format));
}

#[test]
fn joliet_and_plain_names() {
    let dir = tempfile::tempdir().unwrap();
    let long = "Joliet keeps long names with Mixed Case (and spaces).txt";
    let joliet = write(
        dir.path(),
        "joliet.iso",
        &IsoBuilder::new("Joliet")
            .rock_ridge(false)
            .file(&format!("Sub Folder/{long}"), b"long")
            .build()
            .bytes,
    );
    let plain = write(
        dir.path(),
        "plain.iso",
        &IsoBuilder::new("plain")
            .rock_ridge(false)
            .joliet(false)
            .file("readme", b"plain")
            .build()
            .bytes,
    );
    let vfs = ArchiveVfs::default();
    let joliet = Location::local(&joliet);
    assert_eq!(
        names(&list(&vfs, &at(&joliet, "Sub Folder")).unwrap()),
        [long]
    );
    assert_eq!(
        read_all(&vfs, &at(&joliet, &format!("Sub Folder/{long}"))).unwrap(),
        b"long"
    );
    let plain = Location::local(&plain);
    assert_eq!(names(&list(&vfs, &at(&plain, "")).unwrap()), ["README"]);
    assert_eq!(read_all(&vfs, &at(&plain, "README")).unwrap(), b"plain");
    assert_eq!(
        vfs.volume_label(&plain, &CancelToken::default())
            .unwrap()
            .as_deref(),
        Some("PLAIN")
    );
}

#[test]
fn multi_extent_files_read_and_seek_across_extents() {
    let dir = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..50_000_u32).map(|i| (i % 253) as u8).collect();
    let image = write(
        dir.path(),
        "multi.iso",
        &IsoBuilder::new("multi")
            .max_extent(8192, true)
            .file("big.bin", &data)
            .build()
            .bytes,
    );
    let vfs = ArchiveVfs::default();
    let file = at(&Location::local(&image), "big.bin");
    assert_eq!(vfs.stat(&file).unwrap().size, Some(50_000));
    assert_eq!(read_all(&vfs, &file).unwrap(), data);
    support::read_only_file_io(&vfs, &file, &data);
}

#[test]
fn images_are_detected_by_signature_and_name() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = sample().build().bytes;
    let mut mbr = vec![0; 512];
    mbr[0] = 0xEB;
    mbr[510..512].copy_from_slice(&[0x55, 0xAA]);
    let hybrid = IsoBuilder::new("hybrid")
        .system_area(&mbr)
        .file("a.txt", b"a")
        .build()
        .bytes;
    let vfs = ArchiveVfs::default();
    for (name, content) in [
        ("disc.ISO", &bytes),
        ("disc.img", &bytes),
        ("no-extension", &bytes),
        ("usb-stick.img", &hybrid),
    ] {
        let path = write(dir.path(), name, content);
        let root = at(&Location::local(&path), "");
        assert!(!list(&vfs, &root).unwrap().is_empty(), "{name}");
        assert_eq!(
            vfs.info(&root).kind,
            FsKind::from_static("archive/iso"),
            "{name}"
        );
        assert_eq!(
            iso::probe_file(&path),
            Some(iso::DiscKind::Iso9660),
            "{name}"
        );
    }
    assert!(is_archive_name("disc.iso"));
    assert!(is_archive_name("DISC.ISO"));
    assert!(!is_archive_name(".iso"));
    assert!(!is_archive_name("disk.img"), "only by signature");
    // An `.iso` that is not one says so instead of being read as TAR.
    let fake = write(dir.path(), "fake.iso", &vec![b'x'; 70_000]);
    assert!(
        error_text(list(&vfs, &at(&Location::local(&fake), "")))
            .contains("not an ISO 9660 disc image")
    );
    assert_eq!(iso::probe_file(&fake), None);
    // Without the signature, an `.img` is not a disc image.
    let raw = write(dir.path(), "raw.img", &vec![0; 70_000]);
    assert_eq!(iso::probe_file(&raw), None);
    // What Enter opens: archive names, and `.img` files with the signature.
    let image = dir.path().join("usb-stick.img");
    assert!(is_archive_file("usb-stick.img", Some(&image)));
    assert!(is_archive_file("USB.IMG", Some(&image)));
    assert!(!is_archive_file("raw.img", Some(&raw)));
    assert!(!is_archive_file("usb-stick.img", None));
    assert!(is_archive_file("disc.iso", None));
    assert!(
        !is_archive_file("notes.txt", Some(&image)),
        "only .img is probed"
    );
}

#[test]
fn images_inside_archives_and_archives_inside_images() {
    let dir = tempfile::tempdir().unwrap();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("inner.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut zip, b"in the zip").unwrap();
    let zip = zip.finish().unwrap().into_inner();
    let image = IsoBuilder::new("outer")
        .file("archive.zip", &zip)
        .build()
        .bytes;
    let outer = write(dir.path(), "outer.iso", &image);
    let vfs = ArchiveVfs::default();
    let zip_in_iso = at(&Location::local(&outer), "archive.zip");
    assert_eq!(
        read_all(&vfs, &at(&zip_in_iso, "inner.txt")).unwrap(),
        b"in the zip"
    );
    // An image inside a TAR is read through the TAR member.
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(image.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "disc.iso", &image[..])
        .unwrap();
    let tar = write(dir.path(), "images.tar", &tar.into_inner().unwrap());
    let nested = at(&Location::local(&tar), "disc.iso");
    assert_eq!(
        names(&list(&vfs, &at(&nested, "")).unwrap()),
        ["archive.zip"]
    );
    assert_eq!(
        vfs.info(&at(&nested, "")).kind,
        FsKind::from_static("archive/iso")
    );
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(
        dir.path(),
        "conformance.iso",
        &IsoBuilder::new("conformance")
            .file("data/report.txt", b"archive conformance data")
            .file("implicit/deep/x", b"x")
            .build()
            .bytes,
    );
    let vfs = ArchiveVfs::default();
    let container = Location::local(&image);
    let root = at(&container, "");
    support::read_only_info_and_properties(&vfs, &root);
    support::read_only_file_io(
        &vfs,
        &at(&container, "data/report.txt"),
        b"archive conformance data",
    );
    support::read_only_refuses_writes(
        &vfs,
        &at(&container, "data/report.txt"),
        &at(&container, "new.txt"),
    );
    support::read_only_errors_and_cancellation(
        &vfs,
        &root,
        &at(&container, "data/report.txt"),
        &at(&container, "missing"),
    );
    // The registry routes disc images to the archive file system.
    assert_eq!(
        VfsRegistry::default().info(&root).kind,
        FsKind::from_static("archive/iso")
    );
}

#[test]
fn the_index_keeps_duplicates_and_odd_names_and_refuses_too_many_entries() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    // Two Rock Ridge names that are the same.
    let mut built = IsoBuilder::new("dup")
        .file("aaaa.txt", b"1")
        .file("bbbb.txt", b"2")
        .build();
    let nm = built.records["bbbb.txt"].system_use + 44;
    assert_eq!(&built.bytes[nm..nm + 2], b"NM");
    built.bytes[nm + 5..nm + 9].copy_from_slice(b"aaaa");
    let dup = write(dir.path(), "dup.iso", &built.bytes);
    // Both are listed, the later one with a suffix (`member_names`).
    let container = Location::local(&dup);
    assert_eq!(
        names(&list(&vfs, &at(&container, "")).unwrap()),
        ["aaaa (2).txt", "aaaa.txt"]
    );
    assert_eq!(
        read_all(&vfs, &at(&container, "aaaa (2).txt")).unwrap(),
        b"2"
    );
    // `:` and `\` are name characters on Unix (look-alikes on Windows).
    #[cfg(unix)]
    for (byte, name) in [(b':', "a:aa.txt"), (b'\\', "a\\aa.txt")] {
        let mut built = IsoBuilder::new("names").file("aaaa.txt", b"1").build();
        let nm = built.records["aaaa.txt"].system_use + 44;
        built.bytes[nm + 6] = byte;
        let path = write(dir.path(), "odd.iso", &built.bytes);
        let vfs = ArchiveVfs::default();
        assert_eq!(
            names(&list(&vfs, &at(&Location::local(&path), "")).unwrap()),
            [name]
        );
    }
    // The entry limit of the configuration.
    let mut builder = IsoBuilder::new("many");
    for index in 0..30 {
        builder = builder.file(&format!("f{index:02}"), b"");
    }
    let many = write(dir.path(), "many.iso", &builder.build().bytes);
    let limited = vfs.with_config(ArchivesConfig {
        max_entries: 10,
        ..ArchivesConfig::default()
    });
    assert!(error_text(list(&limited, &at(&Location::local(&many), ""))).contains("limit"));
    assert_eq!(
        list(&vfs, &at(&Location::local(&many), "")).unwrap().len(),
        30
    );
}

#[test]
fn stored_members_may_be_as_large_as_the_image_but_not_larger() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![1; 40_000];
    let image = IsoBuilder::new("sizes")
        .file("big.bin", &data)
        .build()
        .bytes;
    let path = write(dir.path(), "sizes.iso", &image);
    // Limits far below the member: the image size still allows it.
    let vfs = ArchiveVfs::default().with_config(ArchivesConfig {
        max_entry_bytes: 1000,
        max_total_bytes: 1000,
        ..ArchivesConfig::default()
    });
    let file = at(&Location::local(&path), "big.bin");
    assert_eq!(read_all(&vfs, &file).unwrap(), data);
    // Many members sharing one extent: their sum may not exceed the image.
    let mut builder = IsoBuilder::new("shared");
    for index in 0..8 {
        builder = builder.file(&format!("copy{index}"), &data);
    }
    let mut built = builder.build();
    let first = built.data["copy0"];
    for index in 1..8 {
        built.set_record_u32(&format!("copy{index}"), 2, first as u32);
    }
    // Drop the other copies' data: eight times 40 000 bytes is more than the image.
    built.bytes.truncate(first * 2048 + 40_960);
    let shared = write(dir.path(), "shared.iso", &built.bytes);
    assert!(
        error_text(list(&vfs, &at(&Location::local(&shared), ""))).contains("limit"),
        "shared extents are bounded by the image size"
    );
}

#[test]
fn members_over_1_gib_and_totals_over_4_gib_list_with_the_default_limits() {
    // A Windows installation DVD: sources/install.wim alone is larger than 1 GiB,
    // all files together larger than 4 GiB. The image is a sparse file, so
    // nothing of that size is written or read.
    const GIB: u64 = 1 << 30;
    let dir = tempfile::tempdir().unwrap();
    let mut built = IsoBuilder::new("win_install")
        .dir("sources")
        .file("sources/install.wim", b"w")
        .file("sources/boot.wim", b"b")
        .file("setup.exe", b"setup")
        .build();
    let wim = 3 * GIB + GIB / 2;
    let boot = 2 * GIB;
    let first = (built.bytes.len() as u64).div_ceil(2048);
    let second = first + wim / 2048;
    built.set_record_u32("sources/install.wim", 2, first as u32);
    built.set_record_u32("sources/install.wim", 10, wim as u32);
    built.set_record_u32("sources/boot.wim", 2, second as u32);
    built.set_record_u32("sources/boot.wim", 10, boot as u32);
    let path = write(dir.path(), "win.iso", &built.bytes);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(second * 2048 + boot)
        .unwrap();
    let vfs = ArchiveVfs::default();
    let image = Location::local(&path);
    let sizes: Vec<_> = list(&vfs, &at(&image, "sources"))
        .unwrap()
        .iter()
        .map(|entry| (entry.name.to_string_lossy().into_owned(), entry.size))
        .collect();
    assert_eq!(
        sizes,
        [
            ("boot.wim".to_owned(), Some(boot)),
            ("install.wim".to_owned(), Some(wim)),
        ]
    );
    assert_eq!(
        names(&list(&vfs, &at(&image, "")).unwrap()),
        ["setup.exe", "sources"]
    );
}

#[test]
fn corrupt_images_are_reported_not_panicked_on() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let mut built = sample().build();
    let docs = built.directory_sector("");
    built.set_record_u32("docs", 2, docs);
    let looped = write(dir.path(), "loop.iso", &built.bytes);
    assert!(error_text(list(&vfs, &at(&Location::local(&looped), ""))).contains("directory loop"));
    let bytes = sample().build().bytes;
    let truncated = write(dir.path(), "truncated.iso", &bytes[..bytes.len() - 4096]);
    let result = list(&vfs, &at(&Location::local(&truncated), ""));
    assert!(result.is_err(), "file data outside a truncated image");
}

#[test]
fn pure_udf_images_need_seven_zip() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "dvd.iso", &iso_builder::udf_recognition_only());
    assert_eq!(iso::probe_file(&path), Some(iso::DiscKind::Udf));
    let empty = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default().with_format(Arc::new(UdfFormat::with_search_path(
        empty.path().as_os_str(),
    )));
    let root = at(&Location::local(&path), "");
    assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/udf"));
    assert_eq!(vfs.info(&root).label, "UDF disc image");
    assert!(error_text(list(&vfs, &root)).contains(iso::UDF_NEEDS_TOOL_MESSAGE));
}

/// The test images are valid for another implementation too: 7-Zip lists the
/// Joliet names and extracts the same data.
#[cfg(unix)]
#[test]
fn seven_zip_reads_the_test_images() {
    let Some(tool) = lcmd_core::vfs::archive::SevenZipFormat::default()
        .tools()
        .into_iter()
        .next()
    else {
        eprintln!("skipped: 7-Zip is not installed");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..30_000_u32).map(|i| (i % 7) as u8).collect();
    let image = write(
        dir.path(),
        "check.iso",
        &IsoBuilder::new("check")
            .max_extent(8192, true)
            .file("Folder With Space/Long file name.txt", b"long")
            .file("big.bin", &data)
            .build()
            .bytes,
    );
    let output = std::process::Command::new(&tool.path)
        .args(["l", "-slt", "-ba", "-tiso", "--"])
        .arg(&image)
        .output()
        .unwrap();
    assert!(output.status.success());
    let listing = String::from_utf8_lossy(&output.stdout);
    assert!(
        listing.contains("Path = Folder With Space/Long file name.txt")
            || listing.contains("Path = Folder With Space\\Long file name.txt"),
        "{listing}"
    );
    assert!(listing.contains("Size = 30000"), "{listing}");
    let extracted = std::process::Command::new(&tool.path)
        .args(["e", "-so", "-tiso", "--"])
        .arg(&image)
        .arg("big.bin")
        .output()
        .unwrap();
    assert!(extracted.status.success());
    assert_eq!(extracted.stdout, data);
}

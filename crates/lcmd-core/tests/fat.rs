//! Read-only browsing of FAT disk images (floppies, superfloppies) through
//! `ArchiveVfs`: detection, listing, reading, properties, the read-only
//! conformance checks and the shared safety checks of the index. The images are
//! written at test time by `support/fat_builder.rs`.
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "support/read_only_conformance.rs"]
mod support;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use fat_builder::{ATTR_HIDDEN, ATTR_READ_ONLY, ATTR_SYSTEM, DEFAULT_MTIME, FatBuilder, Preset};
use lcmd_core::location::ArchivePath;
use lcmd_core::property::{PropertyValue, keys};
use lcmd_core::vfs::archive::{fat, is_archive_file, is_archive_name};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{ArchivesConfig, CancelToken, Entry, EntryKind, FsKind, Location, Vfs, VfsError};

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

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 13 % 251) as u8).collect()
}

fn sample() -> FatBuilder {
    FatBuilder::floppy()
        .label("DOS DISK")
        .file("AUTOEXEC.BAT", b"@echo off\r\n")
        .file("Games/Long folder name/Save game.dat", &pattern(4000))
        .fragmented("Games/Long folder name/Save game.dat")
        .file("readme.txt", b"lower-case 8.3 name")
        .file("IO.SYS", b"system file")
        .attributes("IO.SYS", ATTR_HIDDEN | ATTR_SYSTEM | ATTR_READ_ONLY)
        .dir("EMPTY")
}

#[test]
fn floppy_images_list_folders_long_names_and_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "dos.img", &sample().build().bytes);
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let root = at(&container, "");
    let entries = list(&vfs, &root).unwrap();
    assert_eq!(
        names(&entries),
        ["AUTOEXEC.BAT", "EMPTY", "Games", "IO.SYS", "readme.txt"]
    );
    let info = vfs.info(&root);
    assert_eq!(info.kind, FsKind::from_static("archive/fat"));
    assert_eq!(info.label, "FAT disk image");
    assert_eq!(
        vfs.volume_label(&container, &CancelToken::default())
            .unwrap()
            .as_deref(),
        Some("DOS DISK")
    );
    let system = entries.iter().find(|e| e.name == "IO.SYS").unwrap();
    assert!(system.attrs.hidden, "hidden attribute");
    assert_eq!(
        system.property(keys::WIN_SYSTEM),
        Some(PropertyValue::Bool(true))
    );
    assert_eq!(
        system.property(keys::WIN_READONLY),
        Some(PropertyValue::Bool(true))
    );
    assert_eq!(
        system.property(keys::WIN_ARCHIVE),
        Some(PropertyValue::Bool(false))
    );
    let batch = entries.iter().find(|e| e.name == "AUTOEXEC.BAT").unwrap();
    assert!(!batch.attrs.hidden);
    assert_eq!(batch.kind, EntryKind::File);
    assert_eq!(
        batch.property(keys::WIN_ARCHIVE),
        Some(PropertyValue::Bool(true))
    );
    assert_eq!(
        batch.modified,
        Some(UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME as u64))
    );
    assert_eq!(
        read_all(&vfs, &at(&container, "AUTOEXEC.BAT")).unwrap(),
        b"@echo off\r\n"
    );
    let games = at(&container, "Games/Long folder name");
    assert_eq!(names(&list(&vfs, &games).unwrap()), ["Save game.dat"]);
    assert_eq!(
        read_all(
            &vfs,
            &at(&container, "Games/Long folder name/Save game.dat")
        )
        .unwrap(),
        pattern(4000)
    );
    assert_eq!(
        names(&list(&vfs, &at(&container, "EMPTY")).unwrap()),
        Vec::<String>::new()
    );
}

#[test]
fn every_floppy_format_and_superfloppies() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for (preset, name) in [
        (Preset::Floppy720, "disk.ima"),
        (Preset::Dos1Floppy360, "dos1.dsk"),
        (Preset::Fat16, "fat16.vfd"),
        (Preset::Fat32Small, "fat32.img"),
        (Preset::Fat32, "superfloppy.bin"),
    ] {
        let built = FatBuilder::new(preset)
            .file("Folder/File with a long name.txt", b"long")
            .file("DATA.BIN", &pattern(50_000))
            .fragmented("DATA.BIN")
            .build();
        let path = write(dir.path(), name, &built.bytes);
        let container = Location::local(&path);
        assert_eq!(
            names(&list(&vfs, &at(&container, "")).unwrap()),
            ["DATA.BIN", "Folder"],
            "{name}"
        );
        assert_eq!(
            read_all(&vfs, &at(&container, "DATA.BIN")).unwrap(),
            pattern(50_000),
            "{name}"
        );
        assert_eq!(
            read_all(&vfs, &at(&container, "Folder/File with a long name.txt")).unwrap(),
            b"long"
        );
    }
    // A DOS 1.x floppy has no parameter block: only a floppy name makes it one.
    let dos1 = FatBuilder::new(Preset::Dos1Floppy360)
        .file("A.TXT", b"a")
        .build();
    let unnamed = write(dir.path(), "dos1.bin", &dos1.bytes);
    let root = at(&Location::local(&unnamed), "");
    let _ = list(&vfs, &root);
    assert_ne!(vfs.info(&root).kind, FsKind::from_static("archive/fat"));
}

#[test]
fn images_are_detected_by_content() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = sample().build().bytes;
    let vfs = ArchiveVfs::default();
    for name in [
        "disk.img",
        "DISK.IMA",
        "a.flp",
        "a.vfd",
        "a.dsk",
        "no-extension",
    ] {
        let path = write(dir.path(), name, &bytes);
        let root = at(&Location::local(&path), "");
        assert_eq!(list(&vfs, &root).unwrap().len(), 5, "{name}");
        assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/fat"));
    }
    for name in ["disk.img", "a.ima", "a.flp", "a.vfd", "a.dsk"] {
        assert!(!is_archive_name(name), "{name}: only by content");
    }
    // What Enter opens: floppy names with a FAT boot sector.
    let image = dir.path().join("disk.img");
    assert!(is_archive_file("disk.img", Some(&image)));
    assert!(is_archive_file("DISK.VFD", Some(&image)));
    assert!(!is_archive_file("disk.img", None));
    assert!(
        !is_archive_file("notes.txt", Some(&image)),
        "only floppy names"
    );
    // A random `.img` (raw data, a disk with a partition table) is not one.
    let mut state = 0x9E37_79B9_u32;
    let random: Vec<u8> = (0..1_474_560)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let raw = write(dir.path(), "random.img", &random);
    assert!(!is_archive_file("random.img", Some(&raw)));
    assert!(fat::probe_file(&raw).is_none());
    let mut mbr = vec![0_u8; 1_474_560];
    mbr[..3].copy_from_slice(&[0xFA, 0x33, 0xC0]);
    mbr[446] = 0x80;
    mbr[450] = 0x0C;
    mbr[510..512].copy_from_slice(&[0x55, 0xAA]);
    let disk = write(dir.path(), "hdd.img", &mbr);
    assert!(!is_archive_file("hdd.img", Some(&disk)));
    let zeros = write(dir.path(), "zeros.img", &vec![0; 1_474_560]);
    assert!(!is_archive_file("zeros.img", Some(&zeros)));
    let root = at(&Location::local(&zeros), "");
    let _ = list(&vfs, &root);
    assert_ne!(vfs.info(&root).kind, FsKind::from_static("archive/fat"));
}

#[test]
fn images_inside_archives() {
    let dir = tempfile::tempdir().unwrap();
    let image = sample().build().bytes;
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(image.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "floppy.img", &image[..])
        .unwrap();
    let tar = write(dir.path(), "images.tar", &tar.into_inner().unwrap());
    let vfs = ArchiveVfs::default();
    let nested = at(&Location::local(&tar), "floppy.img");
    assert_eq!(
        read_all(&vfs, &at(&nested, "Games/Long folder name/Save game.dat")).unwrap(),
        pattern(4000)
    );
    // Known once indexed (the name says nothing).
    assert_eq!(
        vfs.info(&at(&nested, "")).kind,
        FsKind::from_static("archive/fat")
    );
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(
        dir.path(),
        "conformance.img",
        &FatBuilder::floppy()
            .file("data/report.txt", b"archive conformance data")
            .file("implicit/deep/x", b"x")
            .file("HIDDEN.TXT", b"h")
            .attributes("HIDDEN.TXT", ATTR_HIDDEN)
            .build()
            .bytes,
    );
    // Images are changed in place where the user may write them: a read-only
    // image file is read-only (tests/fat_write.rs covers writing).
    let mut permissions = std::fs::metadata(&image).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&image, permissions).unwrap();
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
    assert_eq!(
        VfsRegistry::default().info(&root).kind,
        FsKind::from_static("archive/fat")
    );
}

#[test]
fn the_index_refuses_duplicates_and_too_many_entries() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let mut built = FatBuilder::floppy()
        .file("AAAA.TXT", b"1")
        .file("BBBB.TXT", b"2")
        .build();
    let at_entry = built.entries["BBBB.TXT"];
    built.bytes[at_entry..at_entry + 4].copy_from_slice(b"AAAA");
    let dup = write(dir.path(), "dup.img", &built.bytes);
    assert!(
        error_text(list(&vfs, &at(&Location::local(&dup), "")))
            .contains("duplicate or conflicting archive path")
    );
    let mut builder = FatBuilder::floppy();
    for index in 0..30 {
        builder = builder.file(&format!("F{index:02}"), b"");
    }
    let many = write(dir.path(), "many.img", &builder.build().bytes);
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
fn corrupt_images_are_reported_not_panicked_on() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    // A folder that contains itself.
    let mut built = sample().build();
    let games = built.dirs["Games"];
    built.set_entry_cluster("Games/Long folder name", games);
    let looped = write(dir.path(), "loop.img", &built.bytes);
    assert!(error_text(list(&vfs, &at(&Location::local(&looped), ""))).contains("loop"));
    // A file chain that loops: listed, but reading fails.
    let mut built = sample().build();
    let save = "Games/Long folder name/Save game.dat";
    let first = built.files[save];
    let second = built.fat(first);
    built.set_fat(second, first);
    let path = write(dir.path(), "chain.img", &built.bytes);
    let container = Location::local(&path);
    assert!(list(&vfs, &at(&container, "")).is_ok());
    assert!(
        read_all(&vfs, &at(&container, save))
            .unwrap_err()
            .contains("loop")
    );
    // Stored members may be as large as the image, but not larger.
    let data = pattern(40_000);
    let built = FatBuilder::floppy().file("BIG.BIN", &data).build();
    let big = write(dir.path(), "big.img", &built.bytes);
    let small_limits = ArchiveVfs::default().with_config(ArchivesConfig {
        max_entry_bytes: 1000,
        max_total_bytes: 1000,
        ..ArchivesConfig::default()
    });
    assert_eq!(
        read_all(&small_limits, &at(&Location::local(&big), "BIG.BIN")).unwrap(),
        data
    );
}

use super::*;
use crate::property::PropertyValue;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use zip::write::SimpleFileOptions;

fn dir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap()
}

fn root(path: &Path) -> Location {
    member_location(&Location::local(path), Path::new(""))
}

fn member(container: &Location, path: &str) -> Location {
    member_location(container, Path::new(path))
}

fn list(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut result = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |v| result.extend(v))?;
    Ok(result)
}

fn tar_file(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, *data).unwrap();
    }
    tar.into_inner().unwrap()
}

fn zip_file(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        zip.start_file(
            *name,
            // Made on Unix on every system, so that a `\` stays a character
            // of the name (`zip_format::backslash_separates`).
            SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .system(zip::System::Unix),
        )
        .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn formats_nested_and_seek() {
    let dir = dir();
    let nested = zip_file(&[("文.txt", b"abcdef")]);
    let tar = tar_file(&[("folder/inner.zip", &nested), ("folder/empty", b"")]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar).unwrap();
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    bz.write_all(&tar).unwrap();
    let mut xz = liblzma::write::XzEncoder::new(Vec::new(), 6);
    xz.write_all(&tar).unwrap();
    let zstd = zstd::stream::encode_all(Cursor::new(&tar), 1).unwrap();
    for (name, bytes) in [
        ("a.tar", tar),
        ("a.tar.gz", gz.finish().unwrap()),
        ("a.tar.bz2", bz.finish().unwrap()),
        ("a.tar.xz", xz.finish().unwrap()),
        ("a.tar.zst", zstd),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        let vfs = ArchiveVfs::default();
        let archive_root = root(&path);
        assert!(vfs.capabilities().contains(VfsCaps::READ));
        // TAR archives are not changed in place.
        let info = vfs.info(&archive_root);
        assert_eq!(info.read_only, Some(crate::vfs::ReadOnlyReason::Format));
        assert!(!info.caps.intersects(writable::WRITE_CAPS));
        let mut entries = Vec::new();
        vfs.read_dir(&archive_root, &CancelToken::default(), &mut |batch| {
            entries.extend(batch);
        })
        .unwrap();
        assert_eq!(entries[0].name, "folder");
        let inner = member(&Location::local(&path), "folder/inner.zip");
        let nested_file = member(&inner, "文.txt");
        let mut reader = vfs.open_read(&nested_file).unwrap();
        let mut bytes = [0; 3];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"abc");
        reader.seek(SeekFrom::Start(1)).unwrap();
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"bcdef");
    }
}

#[test]
fn standalone_compressed_and_cache_invalidation() {
    let dir = dir();
    let path = dir.path().join("hello.gz");
    let make = |data: &[u8]| {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(data).unwrap();
        gz.finish().unwrap()
    };
    fs::write(&path, make(b"one")).unwrap();
    let vfs = ArchiveVfs::default();
    assert_eq!(list(&vfs, &root(&path)).unwrap()[0].name, "hello");
    let loc = member(&Location::local(&path), "hello");
    let mut old = vfs.open_read(&loc).unwrap();
    fs::write(&path, make(b"changed content")).unwrap();
    assert_eq!(vfs.stat(&loc).unwrap().size, Some(15));
    assert!(old.seek(SeekFrom::Start(0)).is_ok());
    assert!(old.seek(SeekFrom::Start(1)).is_err() || old.read_to_end(&mut Vec::new()).is_err());
    let mut data = Vec::new();
    vfs.open_read(&loc).unwrap().read_to_end(&mut data).unwrap();
    assert_eq!(data, b"changed content");
}

#[test]
fn makes_names_safe_and_rejects_duplicates_and_limits() {
    let dir = dir();
    let path = dir.path().join("bad.zip");
    // Unsafe names are listed under safe names (`member_names`).
    let outside = super::member_names::outside_folder_name();
    let backslash = if cfg!(windows) {
        "dir\u{FF3C}escape"
    } else {
        "dir\\escape"
    };
    for (name, shown) in [
        ("../evil", outside.as_str()),
        ("/absolute", "absolute"),
        ("C:/escape", "escape"),
        ("dir\\escape", backslash),
    ] {
        fs::write(&path, zip_file(&[(name, b"bad")])).unwrap();
        let entries = list(&ArchiveVfs::default(), &root(&path)).unwrap();
        assert_eq!(entries.len(), 1, "{name}");
        assert_eq!(entries[0].name, shown, "{name}");
    }
    // Two names that are the same once made safe: both kept.
    fs::write(&path, zip_file(&[("dup", b"a"), ("./dup", b"b")])).unwrap();
    let mut names: Vec<_> = list(&ArchiveVfs::default(), &root(&path))
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    names.sort();
    assert_eq!(names, ["dup", "dup (2)"]);
    let mut duplicate = zip_file(&[("abc", b"a"), ("def", b"b")]);
    for i in 0..duplicate.len() - 3 {
        if &duplicate[i..i + 3] == b"def" {
            duplicate[i..i + 3].copy_from_slice(b"abc");
        }
    }
    fs::write(&path, duplicate).unwrap();
    assert!(list(&ArchiveVfs::default(), &root(&path)).is_err());
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_link_name("../../outside").unwrap();
    header.set_cksum();
    tar.append_data(&mut header, "link", &[][..]).unwrap();
    let path = dir.path().join("bad.tar");
    fs::write(&path, tar.into_inner().unwrap()).unwrap();
    // A link that leaves the archive is listed as broken, never followed.
    let entries = list(&ArchiveVfs::default(), &root(&path)).unwrap();
    assert!(matches!(
        entries[0].kind,
        EntryKind::Symlink { broken: true, .. }
    ));
    let path = dir.path().join("limit.zip");
    fs::write(&path, zip_file(&[("bomb", &vec![0; 10_000])])).unwrap();
    let config = ArchivesConfig {
        max_compression_ratio: 2,
        ..ArchivesConfig::default()
    };
    assert!(list(&ArchiveVfs::new(config), &root(&path)).is_err());
    let config = ArchivesConfig {
        max_compression_ratio: 1000,
        max_entry_bytes: 9999,
        ..ArchivesConfig::default()
    };
    assert!(list(&ArchiveVfs::new(config), &root(&path)).is_err());
    assert!(
        ArchiveVfs::default()
            .stat(&member(&Location::local(&path), "../bomb"))
            .is_err()
    );
}

#[test]
fn archive_errors_and_poisoned_cache_are_reported() {
    let dir = dir();
    let path = dir.path().join("invalid.zip");
    fs::write(&path, b"PK\x03\x04 not a zip").unwrap();
    assert!(matches!(
        list(&ArchiveVfs::default(), &root(&path)),
        Err(VfsError::InvalidArchive { .. })
    ));

    fs::write(&path, zip_file(&[("file", b"ok")])).unwrap();
    let vfs = ArchiveVfs::default();
    let cache = vfs.cache.clone();
    let _ = std::panic::catch_unwind(move || {
        let _guard = cache.lock().unwrap();
        panic!("poison archive cache for test");
    });
    assert!(matches!(
        list(&vfs, &root(&path)),
        Err(VfsError::LockPoisoned("archive index cache"))
    ));
}

#[test]
fn rejects_corruption_and_honors_cancel() {
    let dir = dir();
    let path = dir.path().join("bad.zip");
    let mut bytes = zip_file(&[("x", b"abcdefghij")]);
    let start = {
        let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        usize::try_from(zip.by_index(0).unwrap().data_start().unwrap()).unwrap()
    };
    bytes[start] ^= 0x20;
    fs::write(&path, bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let loc = member(&Location::local(&path), "x");
    assert!(
        vfs.open_read(&loc)
            .unwrap()
            .read_to_end(&mut Vec::new())
            .is_err()
    );
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        vfs.read_dir(&root(&path), &cancel, &mut |_| {}),
        Err(VfsError::Cancelled)
    ));

    fs::write(&path, zip_file(&[("x", b"data")])).unwrap();
    let cancel = CancelToken::default();
    let mut reader =
        open_read_with_cancel(&vfs, &member(&Location::local(&path), "x"), &cancel).unwrap();
    cancel.cancel();
    assert_eq!(
        reader.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::Other
    );
}

#[test]
fn zip_links_pax_paths_and_tree_limits() {
    let dir = dir();
    let path = dir.path().join("links.zip");
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.add_symlink("link", "../outside", SimpleFileOptions::default())
        .unwrap();
    fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
    let entries = list(&ArchiveVfs::default(), &root(&path)).unwrap();
    assert_eq!(
        entries[0].kind,
        EntryKind::Symlink {
            target: "../outside".into(),
            broken: true,
            to_dir: false,
        }
    );

    let escaped = Path::new(&super::member_names::outside_folder_name())
        .join("escape")
        .to_string_lossy()
        .into_owned();
    for (name, shown) in [
        ("long/文.txt", "long/文.txt"),
        ("../escape", escaped.as_str()),
    ] {
        let mut tar = tar::Builder::new(Vec::new());
        tar.append_pax_extensions([("path", name.as_bytes())])
            .unwrap();
        let mut header = tar::Header::new_ustar();
        header.set_size(3);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "placeholder", &b"abc"[..])
            .unwrap();
        let path = dir.path().join("pax.tar");
        fs::write(&path, tar.into_inner().unwrap()).unwrap();
        let vfs = ArchiveVfs::default();
        assert!(list(&vfs, &root(&path)).is_ok());
        let loc = member(&Location::local(&path), shown);
        let mut data = Vec::new();
        vfs.open_read(&loc).unwrap().read_to_end(&mut data).unwrap();
        assert_eq!(data, b"abc");
    }

    let path = dir.path().join("tree.zip");
    fs::write(&path, zip_file(&[("a/b/c", b"v")])).unwrap();
    let config = ArchivesConfig {
        max_entries: 2,
        ..ArchivesConfig::default()
    };
    assert!(list(&ArchiveVfs::new(config), &root(&path)).is_err());
}

#[test]
fn standalone_other_codecs() {
    let dir = dir();
    let bytes = b"standalone content";
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    bz.write_all(bytes).unwrap();
    let mut xz = liblzma::write::XzEncoder::new(Vec::new(), 6);
    xz.write_all(bytes).unwrap();
    for (name, data) in [
        ("one.bz2", bz.finish().unwrap()),
        ("one.xz", xz.finish().unwrap()),
        ("one.zst", zstd::stream::encode_all(&bytes[..], 1).unwrap()),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, data).unwrap();
        let vfs = ArchiveVfs::default();
        let loc = list(&vfs, &root(&path)).unwrap().remove(0).location;
        let mut result = Vec::new();
        vfs.open_read(&loc)
            .unwrap()
            .read_to_end(&mut result)
            .unwrap();
        assert_eq!(result, bytes);
    }
}

#[test]
fn zip64_entry_count_and_preflight_limit() {
    let dir = dir();
    let path = dir.path().join("many.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    for i in 0..65_536 {
        zip.start_file(format!("f{i}"), SimpleFileOptions::default())
            .unwrap();
    }
    zip.finish().unwrap();
    let vfs = ArchiveVfs::default();
    assert_eq!(list(&vfs, &root(&path)).unwrap().len(), 65_536);
    let config = ArchivesConfig {
        max_entries: 100,
        ..ArchivesConfig::default()
    };
    assert!(list(&ArchiveVfs::new(config), &root(&path)).is_err());
}

#[test]
fn limits_apply_to_nested_and_total_sizes() {
    let dir = dir();
    let path = dir.path().join("outer.tar");
    let nested = tar_file(&[("a", b"123"), ("b", b"456")]);
    fs::write(&path, tar_file(&[("inner.tar", &nested)])).unwrap();
    let inner = member(&Location::local(&path), "inner.tar");
    let nested_root = member(&inner, "");
    let config = ArchivesConfig {
        max_nested_depth: 1,
        ..ArchivesConfig::default()
    };
    assert!(list(&ArchiveVfs::new(config), &nested_root).is_err());
    let config = ArchivesConfig {
        max_total_bytes: 5,
        ..ArchivesConfig::default()
    };
    let direct = dir.path().join("direct.tar");
    fs::write(&direct, nested).unwrap();
    assert!(list(&ArchiveVfs::new(config), &root(&direct)).is_err());
}

#[test]
fn repeated_directory_listing_uses_cached_index() {
    let dir = dir();
    let path = dir.path().join("large.tar");
    let mut tar = tar::Builder::new(fs::File::create(&path).unwrap());
    for i in 0..100_000 {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, format!("f{i}"), &[][..])
            .unwrap();
    }
    tar.finish().unwrap();
    let vfs = ArchiveVfs::default();
    let started = std::time::Instant::now();
    assert_eq!(list(&vfs, &root(&path)).unwrap().len(), 100_000);
    let initial = started.elapsed();
    let started = std::time::Instant::now();
    assert_eq!(list(&vfs, &root(&path)).unwrap().len(), 100_000);
    let cached = started.elapsed();
    eprintln!("100k archive entries: initial {initial:?}, cached {cached:?}");
    if !cfg!(debug_assertions) {
        assert!(initial < std::time::Duration::from_secs(1));
        assert!(cached < std::time::Duration::from_secs(1));
    }
}

fn write_zip(path: &Path) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let deflated = zip::write::FullFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o640);
    zip.add_directory(
        "docs/",
        SimpleFileOptions::default().unix_permissions(0o750),
    )
    .unwrap();
    zip.start_file("docs/a.txt", deflated.with_file_comment("first file"))
        .unwrap();
    zip.write_all(&b"hello hello hello hello"[..]).unwrap();
    zip.start_file(
        "raw.bin",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(b"raw").unwrap();
    zip.finish().unwrap();
}

fn owned_tar() -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_size(0);
    header.set_mode(0o755);
    header.set_uid(1000);
    header.set_gid(100);
    header.set_username("alice").unwrap();
    header.set_groupname("users").unwrap();
    header.set_cksum();
    tar.append_data(&mut header, "dir/", &[][..]).unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o4755);
    header.set_uid(0);
    header.set_gid(0);
    header.set_username("root").unwrap();
    header.set_groupname("root").unwrap();
    header.set_cksum();
    tar.append_data(&mut header, "dir/setuid", &b"#!sh"[..])
        .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "implicit/child", &b"ok"[..])
        .unwrap();
    tar.into_inner().unwrap()
}

fn by_name<'a>(entries: &'a [Entry], name: &str) -> &'a Entry {
    entries
        .iter()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("{name} missing"))
}

/// Every extra property of `entry` is declared in `info` with the right type and
/// readable through `Entry::property`.
fn assert_declared(info: &FsInfo, entry: &Entry) {
    for (key, value) in entry.extra.iter() {
        let descriptor = info
            .property(key)
            .unwrap_or_else(|| panic!("{key} not declared by {}", info.kind));
        assert_eq!(descriptor.ty, value.ty(), "{key}");
        assert_eq!(entry.property(key).as_ref(), Some(value), "{key}");
    }
}

#[test]
fn archive_names_are_recognised_by_the_format_list() {
    for name in [
        "data.ZIP",
        "data.tar",
        "data.TAR.GZ",
        "data.tgz",
        "data.tbz",
        "data.tbz2",
        "data.tar.bz2",
        "data.txz",
        "data.tar.xz",
        "data.tzst",
        "data.tar.zst",
        "data.tar.zstd",
        "data.gz",
        "data.bz2",
        "data.xz",
        "data.zst",
        "data.zstd",
        "data.RAR",
        "movie.part1.rar",
        "data.7z",
        "DATA.7Z",
    ] {
        assert!(is_archive_name(name), "{name}");
    }
    for name in [
        "zip",
        ".zip",
        "data.zip.txt",
        ".7z",
        "data.7z.001",
        "notes.txt",
        "",
    ] {
        assert!(!is_archive_name(name), "{name}");
    }
    let vfs = ArchiveVfs::default();
    assert_eq!(
        vfs.format_for_name("a.tgz").map(|format| format.kind()),
        Some(FsKind::from_static("archive/tar.gz"))
    );
    assert_eq!(
        vfs.format_for_name("a.gz").map(|format| format.kind()),
        Some(FsKind::from_static("archive/gz"))
    );
    let mut kinds: Vec<_> = vfs.formats().iter().map(|format| format.kind()).collect();
    let count = kinds.len();
    kinds.sort();
    kinds.dedup();
    assert_eq!(kinds.len(), count, "format kinds are unique");
    assert!(kinds.iter().all(|kind| kind.family() == "archive"));
}

#[test]
fn info_describes_each_format() {
    let dir = dir();
    let zip = dir.path().join("a.zip");
    write_zip(&zip);
    let tar = dir.path().join("a.tar");
    fs::write(&tar, owned_tar()).unwrap();
    let tgz = dir.path().join("a.tgz");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&owned_tar()).unwrap();
    fs::write(&tgz, gz.finish().unwrap()).unwrap();
    let single = dir.path().join("notes.txt.gz");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(b"notes").unwrap();
    fs::write(&single, gz.finish().unwrap()).unwrap();
    let rar_file = dir.path().join("a.rar");
    fs::write(&rar_file, b"Rar!\x1a\x07\x01\x00not really").unwrap();
    // Detected by its signature, whatever the name.
    let seven_zip_file = dir.path().join("a.bin");
    fs::write(&seven_zip_file, b"7z\xBC\xAF\x27\x1C\x00\x04not really").unwrap();
    // Content decides, not the name.
    let misnamed = dir.path().join("really-zip.tar");
    fs::copy(&zip, &misnamed).unwrap();

    let vfs = ArchiveVfs::default();
    for (path, kind, label, permissions, resolution) in [
        (
            &zip,
            "archive/zip",
            "ZIP archive",
            PermissionModel::Posix,
            2,
        ),
        (
            &tar,
            "archive/tar",
            "TAR archive",
            PermissionModel::Posix,
            1,
        ),
        (
            &tgz,
            "archive/tar.gz",
            "Gzip-compressed TAR archive",
            PermissionModel::Posix,
            1,
        ),
        (
            &single,
            "archive/gz",
            "Gzip-compressed file",
            PermissionModel::None,
            1,
        ),
        (
            &rar_file,
            "archive/rar",
            "RAR archive",
            PermissionModel::None,
            1,
        ),
        (
            &seven_zip_file,
            "archive/7z",
            "7-Zip archive",
            PermissionModel::Posix,
            1,
        ),
        (
            &misnamed,
            "archive/zip",
            "ZIP archive",
            PermissionModel::Posix,
            2,
        ),
    ] {
        // Before and after indexing (the second answer comes from the cached index).
        for _ in 0..2 {
            let info = vfs.info(&root(path));
            assert_eq!(info.kind, FsKind::new(kind), "{}", path.display());
            assert_eq!(info.label, label);
            assert_eq!(info.caps, VfsCaps::READ, "no SEEK: members re-read to seek");
            assert!(vfs.capabilities().contains(info.caps));
            assert_eq!(info.read_only, Some(ReadOnlyReason::Format));
            assert_eq!(info.traits.case, CaseSensitivity::Sensitive);
            assert_eq!(info.traits.directories, DirectoryModel::Real);
            assert_eq!(info.traits.permissions, permissions);
            assert_eq!(
                info.traits.mtime_resolution,
                Duration::from_secs(resolution)
            );
            assert!(info.traits.names.validate("a:b").is_err());
            assert!(info.traits.names.validate("back\\slash").is_err());
            assert!(info.traits.names.validate(&"x".repeat(1000)).is_ok());
            let _ = list(&vfs, &root(path));
        }
    }
    let rar_info = vfs.info(&root(&rar_file));
    assert!(rar_info.traits.names.validate("tab\there").is_err());
    assert!(rar_info.property(keys::ENCRYPTED).is_some());
    let seven_zip_info = vfs.info(&root(&seven_zip_file));
    assert!(seven_zip_info.traits.names.validate("tab\there").is_err());
    for key in [
        keys::COMPRESSED_SIZE,
        keys::METHOD,
        keys::CRC32,
        keys::ENCRYPTED,
        crate::property::keys::UNIX_MODE,
    ] {
        assert!(seven_zip_info.property(key).is_some(), "{key}");
    }

    // Nested archives are described by name without decompressing them.
    let outer = dir.path().join("outer.tar");
    fs::write(
        &outer,
        tar_file(&[("inner.zip", &zip_file(&[("x", b"y")]))]),
    )
    .unwrap();
    let inner = member(&Location::local(&outer), "inner.zip");
    let fresh = ArchiveVfs::default();
    assert_eq!(
        fresh.info(&member(&inner, "")).kind,
        FsKind::from_static("archive/zip")
    );
    // Unknown content and non-archive locations get a generic archive info.
    let text = dir.path().join("plain.txt");
    fs::write(&text, b"short").unwrap();
    let unknown = vfs.info(&root(&text));
    assert_eq!(unknown.kind, FsKind::from_static("archive"));
    assert_eq!(unknown.read_only, Some(ReadOnlyReason::Format));
    assert_eq!(
        vfs.info(&Location::local(dir.path())).kind,
        FsKind::from_static("archive")
    );
}

#[test]
fn zip_entries_carry_archive_properties() {
    let dir = dir();
    let path = dir.path().join("props.zip");
    write_zip(&path);
    let vfs = ArchiveVfs::default();
    let info = vfs.info(&root(&path));
    let top = list(&vfs, &root(&path)).unwrap();
    let raw = by_name(&top, "raw.bin");
    assert_eq!(
        raw.property(keys::METHOD),
        Some(PropertyValue::text("stored"))
    );
    assert_eq!(
        raw.property(keys::COMPRESSED_SIZE),
        Some(PropertyValue::Size(3))
    );
    assert_eq!(
        raw.property(keys::CRC32),
        Some(PropertyValue::UInt(u64::from(crc32fast::hash(b"raw"))))
    );
    let docs = by_name(&top, "docs");
    assert!(docs.is_dir());
    // The zip writer records Unix modes only when it runs on a Unix system.
    if cfg!(unix) {
        assert_eq!(
            docs.property(property::keys::UNIX_MODE),
            Some(PropertyValue::Mode(0o040_750))
        );
    }
    let inner = list(&vfs, &docs.location).unwrap();
    let file = by_name(&inner, "a.txt");
    assert_eq!(
        file.property(keys::METHOD),
        Some(PropertyValue::text("deflate"))
    );
    assert_eq!(
        file.property(keys::COMMENT),
        Some(PropertyValue::text("first file"))
    );
    if cfg!(unix) {
        assert_eq!(
            file.property(property::keys::UNIX_MODE),
            Some(PropertyValue::Mode(0o100_640))
        );
    }
    let Some(PropertyValue::Size(compressed)) = file.property(keys::COMPRESSED_SIZE) else {
        panic!("no compressed size");
    };
    assert!(compressed < 23);
    // Whether a member is encrypted is known for every ZIP member.
    assert_eq!(
        file.property(keys::ENCRYPTED),
        Some(PropertyValue::Bool(false))
    );
    assert_eq!(file.property(keys::USER), None);
    for entry in top.iter().chain(&inner) {
        assert_declared(&info, entry);
        // The mode is a property only: copies out of the archive must not apply it.
        assert_eq!(entry.attrs.unix_mode, None);
        assert!(entry.attrs.readonly);
    }
    assert_eq!(vfs.stat(&file.location).unwrap().extra, file.extra);
}

#[test]
fn tar_entries_carry_owners_and_modes_but_never_apply_them() {
    let dir = dir();
    let path = dir.path().join("owned.tar");
    fs::write(&path, owned_tar()).unwrap();
    let vfs = ArchiveVfs::default();
    let info = vfs.info(&root(&path));
    let top = list(&vfs, &root(&path)).unwrap();
    let directory = by_name(&top, "dir");
    assert_eq!(
        directory.property(property::keys::UNIX_MODE),
        Some(PropertyValue::Mode(0o040_755))
    );
    assert_eq!(
        directory.property(property::keys::UNIX_UID),
        Some(PropertyValue::UInt(1000))
    );
    assert_eq!(
        directory.property(keys::USER),
        Some(PropertyValue::text("alice"))
    );
    assert_eq!(
        directory.property(keys::GROUP),
        Some(PropertyValue::text("users"))
    );
    // Implicit directories (only parents of members) are listed as directories
    // without metadata.
    let implicit = by_name(&top, "implicit");
    assert!(implicit.is_dir());
    assert!(implicit.extra.is_empty());
    let children = list(&vfs, &directory.location).unwrap();
    let setuid = by_name(&children, "setuid");
    assert_eq!(
        setuid.property(property::keys::UNIX_MODE),
        Some(PropertyValue::Mode(0o104_755))
    );
    assert_eq!(
        setuid.property(property::keys::UNIX_GID),
        Some(PropertyValue::UInt(0))
    );
    assert_eq!(
        setuid.property(keys::USER),
        Some(PropertyValue::text("root"))
    );
    assert_eq!(setuid.property(keys::METHOD), None);
    for entry in top.iter().chain(&children) {
        assert_declared(&info, entry);
        assert_eq!(entry.attrs.unix_mode, None, "{:?}", entry.name);
        assert_eq!(entry.attrs.uid, None);
        assert_eq!(entry.attrs.gid, None);
    }
    let mut data = Vec::new();
    vfs.open_read(&setuid.location)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"#!sh");
}

#[test]
fn single_compressed_files_report_method_and_compressed_size() {
    let dir = dir();
    let path = dir.path().join("log.txt.xz");
    let mut xz = liblzma::write::XzEncoder::new(Vec::new(), 6);
    xz.write_all(&[b'x'; 4096]).unwrap();
    let bytes = xz.finish().unwrap();
    fs::write(&path, &bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let entries = list(&vfs, &root(&path)).unwrap();
    let file = by_name(&entries, "log.txt");
    assert_eq!(file.size, Some(4096));
    assert_eq!(file.property(keys::METHOD), Some(PropertyValue::text("xz")));
    assert_eq!(
        file.property(keys::COMPRESSED_SIZE),
        Some(PropertyValue::Size(bytes.len() as u64))
    );
    assert_declared(&vfs.info(&root(&path)), file);
}

#[test]
fn mislabelled_compressed_tar_is_still_read_as_tar() {
    let dir = dir();
    // bzip2 content under a gzip TAR name: the TAR name wins, the content decides the
    // codec.
    let path = dir.path().join("wrong.tar.gz");
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    bz.write_all(&tar_file(&[("inside.txt", b"data")])).unwrap();
    fs::write(&path, bz.finish().unwrap()).unwrap();
    let vfs = ArchiveVfs::default();
    let entries = list(&vfs, &root(&path)).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "inside.txt");
    assert_eq!(
        vfs.info(&root(&path)).kind,
        FsKind::from_static("archive/tar.bz2")
    );
    // Without a TAR name the same content is one compressed file.
    let single = dir.path().join("wrong.bz2");
    fs::copy(&path, &single).unwrap();
    assert_eq!(list(&vfs, &root(&single)).unwrap()[0].name, "wrong");
}

/// A test format: `TESTARC\n` then `flags name size\n` headers and the data of each
/// member after the last header (`end\n`). Flags: `d` directory, `e` encrypted, `c`
/// wrong CRC, `-` none.
struct TestFormat {
    access: ArchiveAccess,
}

impl ArchiveFormat for TestFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/test")
    }
    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed("Test archive")
    }
    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".testarc"])
    }
    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.magic.starts_with(b"TESTARC\n")
    }
    fn access(&self) -> ArchiveAccess {
        self.access
    }
    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut text = String::new();
        match input {
            ArchiveInput::Reader(reader) | ArchiveInput::ReaderAndPath(reader, _) => reader
                .take(4096)
                .read_to_string(&mut text)
                .map_err(|e| builder.parse_error(e))?,
            ArchiveInput::LocalPath(path) => {
                text = fs::read_to_string(path).map_err(|e| builder.read_error(e))?;
                text.len()
            }
        };
        let headers = text
            .split_once("end\n")
            .ok_or_else(|| builder.invalid("no end"))?
            .0;
        let mut offset = headers.len() as u64 + 4;
        for line in headers.lines().skip(1) {
            let mut parts = line.split(' ');
            let (Some(flags), Some(name), Some(size)) = (parts.next(), parts.next(), parts.next())
            else {
                return Err(builder.invalid("bad header"));
            };
            let size: u64 = size.parse().map_err(|_| builder.invalid("bad size"))?;
            let member = if flags.contains('d') {
                Member::directory()
            } else {
                let data = text.as_bytes()[usize::try_from(offset).unwrap()..]
                    [..usize::try_from(size).unwrap()]
                    .to_vec();
                let crc = crc32fast::hash(&data) ^ u32::from(flags.contains('c'));
                let member = Member {
                    offset,
                    crc32: Some(crc),
                    encrypted: Some(flags.contains('e')),
                    method: Some(builder.intern("test")),
                    ..Member::file(size)
                };
                offset += size;
                member
            };
            builder.add(name.as_bytes(), member, builder.archive_size())?;
        }
        builder.set_state(Arc::new(String::from("state")));
        Ok(())
    }
    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        assert_eq!(
            context
                .state
                .and_then(|state| state.downcast_ref::<String>())
                .map(String::as_str),
            Some("state")
        );
        let mut reader: Box<dyn ReadSeek + Send> = match input {
            ArchiveInput::Reader(reader) | ArchiveInput::ReaderAndPath(reader, _) => reader,
            ArchiveInput::LocalPath(path) => Box::new(fs::File::open(path)?),
        };
        reader.seek(SeekFrom::Start(member.offset))?;
        Ok(Box::new(reader.take(member.size)))
    }
    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[keys::METHOD, keys::CRC32, keys::ENCRYPTED])
    }
}

fn test_archive(headers: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let mut text = b"TESTARC\n".to_vec();
    for (flags, name, data) in headers {
        text.extend_from_slice(format!("{flags} {name} {}\n", data.len()).as_bytes());
    }
    text.extend_from_slice(b"end\n");
    for (_, _, data) in headers {
        text.extend_from_slice(data);
    }
    text
}

#[test]
fn custom_formats_can_be_added() {
    let dir = dir();
    let path = dir.path().join("custom.testarc");
    fs::write(
        &path,
        test_archive(&[
            ("d", "folder", b""),
            ("-", "folder/hello.txt", b"hello"),
            ("e", "secret", b"xyz"),
            ("c", "corrupt", b"abc"),
        ]),
    )
    .unwrap();
    // Without the format the file is not an archive.
    assert!(list(&ArchiveVfs::default(), &root(&path)).is_err());
    assert!(!is_archive_name("custom.testarc"));

    let format: Arc<dyn ArchiveFormat> = Arc::new(TestFormat {
        access: ArchiveAccess::Reader,
    });
    let vfs = ArchiveVfs::default().with_format(format.clone());
    assert!(vfs.is_archive_name("x.TESTARC"));
    assert_eq!(vfs.formats()[0].kind(), FsKind::from_static("archive/test"));
    assert_eq!(
        vfs.formats().len(),
        builtin_formats().len() + 1,
        "added in front of the built-ins"
    );
    let info = vfs.info(&root(&path));
    assert_eq!(info.kind, FsKind::from_static("archive/test"));
    assert_eq!(info.label, "Test archive");
    assert_eq!(info.read_only, Some(ReadOnlyReason::Format));
    let top = list(&vfs, &root(&path)).unwrap();
    assert_eq!(top.len(), 3);
    for entry in &top {
        assert_declared(&info, entry);
    }
    let hello = member(&Location::local(&path), "folder/hello.txt");
    let mut data = Vec::new();
    vfs.open_read(&hello)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"hello");
    assert_eq!(
        vfs.stat(&hello).unwrap().property(keys::METHOD),
        Some(PropertyValue::text("test"))
    );
    // Encrypted members are listed but refused; a CRC the format reports is checked.
    let secret = member(&Location::local(&path), "secret");
    assert_eq!(
        vfs.stat(&secret).unwrap().property(keys::ENCRYPTED),
        Some(PropertyValue::Bool(true))
    );
    assert!(matches!(
        vfs.open_read(&secret),
        Err(VfsError::InvalidArchive { reason, .. }) if reason.contains("encrypted")
    ));
    let corrupt = member(&Location::local(&path), "corrupt");
    let error = vfs
        .open_read(&corrupt)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    // Writes are refused like for every archive.
    assert!(
        vfs.create_dir(&member(&Location::local(&path), "new"))
            .is_err()
    );
}

#[test]
fn custom_formats_get_the_shared_safety_checks() {
    let dir = dir();
    let vfs = ArchiveVfs::default().with_format(Arc::new(TestFormat {
        access: ArchiveAccess::Reader,
    }));
    let path = dir.path().join("bad.testarc");
    // Names are made safe for every format (`member_names`): never refused,
    // never `..` or absolute.
    for name in ["../escape", "/absolute", "C:/drive", "a\\b"] {
        fs::write(&path, test_archive(&[("-", name, b"x")])).unwrap();
        let vfs = vfs.with_config(ArchivesConfig::default());
        let entries = list(&vfs, &root(&path)).unwrap();
        assert_eq!(entries.len(), 1, "{name}");
        let shown = Path::new(&entries[0].name);
        assert!(
            matches!(
                shown.components().collect::<Vec<_>>()[..],
                [std::path::Component::Normal(_)]
            ),
            "{name}"
        );
    }
    // Two members of one name: both listed.
    fs::write(
        &path,
        test_archive(&[("-", "dup", b"a"), ("-", "dup", b"b")]),
    )
    .unwrap();
    let vfs2 = vfs.with_config(ArchivesConfig::default());
    assert_eq!(list(&vfs2, &root(&path)).unwrap().len(), 2);
    fs::write(&path, test_archive(&[("-", "big", &[b'x'; 100])])).unwrap();
    let limited = vfs.with_config(ArchivesConfig {
        max_entry_bytes: 99,
        ..ArchivesConfig::default()
    });
    assert!(list(&limited, &root(&path)).is_err());
    assert!(list(&vfs, &root(&path)).is_ok());
    let limited = vfs.with_config(ArchivesConfig {
        max_entries: 1,
        ..ArchivesConfig::default()
    });
    fs::write(&path, test_archive(&[("-", "a/b", b"x")])).unwrap();
    assert!(list(&limited, &root(&path)).is_err());
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        vfs.read_dir(&root(&path), &cancel, &mut |_| {}),
        Err(VfsError::Cancelled)
    ));
}

#[test]
fn local_path_formats_refuse_nested_archives() {
    let dir = dir();
    let vfs = ArchiveVfs::default().with_format(Arc::new(TestFormat {
        access: ArchiveAccess::LocalPath,
    }));
    let path = dir.path().join("direct.testarc");
    fs::write(&path, test_archive(&[("-", "f", b"data")])).unwrap();
    let mut data = Vec::new();
    vfs.open_read(&member(&Location::local(&path), "f"))
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"data");

    let outer = dir.path().join("outer.tar");
    fs::write(
        &outer,
        tar_file(&[("inner.testarc", &test_archive(&[("-", "f", b"data")]))]),
    )
    .unwrap();
    let inner = member(&Location::local(&outer), "inner.testarc");
    assert!(matches!(
        list(&vfs, &member(&inner, "")),
        Err(VfsError::InvalidArchive { reason, .. })
            if reason == "Test archive inside another archive must be unpacked first"
    ));
}

#[test]
fn zip_and_tar_members_report_their_modification_time() {
    use std::time::{Duration, UNIX_EPOCH};
    let dir = dir();
    let seconds = 1_700_000_000_u32;
    let expected = UNIX_EPOCH + Duration::from_secs(u64::from(seconds));

    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o644);
    header.set_mtime(u64::from(seconds));
    header.set_cksum();
    tar.append_data(&mut header, "dir/file", &b"ok"[..])
        .unwrap();
    let path = dir.path().join("t.tar");
    fs::write(&path, tar.into_inner().unwrap()).unwrap();

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .with_extended_timestamp(Some(seconds), None, None)
        .unwrap();
    zip.start_file("dir/file", options).unwrap();
    zip.write_all(b"ok").unwrap();
    let zip_path = dir.path().join("z.zip");
    fs::write(&zip_path, zip.finish().unwrap().into_inner()).unwrap();

    let vfs = ArchiveVfs::default();
    for path in [&path, &zip_path] {
        let entries = list(&vfs, &member(&Location::local(path), "dir")).unwrap();
        assert_eq!(
            by_name(&entries, "file").modified,
            Some(expected),
            "{path:?}"
        );
        let top = list(&vfs, &root(path)).unwrap();
        assert!(by_name(&top, "dir").is_dir(), "{path:?}");
    }
}

/// [`TestFormat`] that appends to its archive file while indexing it, the
/// first `changes` times (as a write on another thread would).
struct ChangingFormat {
    path: PathBuf,
    changes: AtomicU32,
    calls: AtomicU32,
}

impl ArchiveFormat for ChangingFormat {
    fn kind(&self) -> FsKind {
        TestFormat {
            access: ArchiveAccess::Reader,
        }
        .kind()
    }
    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed("Changing test archive")
    }
    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".testarc"])
    }
    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.magic.starts_with(b"TESTARC\n")
    }
    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = TestFormat {
            access: ArchiveAccess::Reader,
        }
        .index(input, builder);
        let left = self.changes.load(Ordering::SeqCst);
        if left > 0 {
            self.changes.store(left - 1, Ordering::SeqCst);
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .unwrap();
            file.write_all(b"x").unwrap();
        }
        result
    }
    fn open_member(
        &self,
        _input: ArchiveInput<'_>,
        _member: &Member,
        _context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        Err(io::Error::other("not needed"))
    }
}

/// An archive that changes while it is indexed (lcmd writing into a disk
/// image on another thread) is read again; one that keeps changing fails.
#[test]
fn archives_that_change_while_indexed_are_read_again() {
    let dir = dir();
    let path = dir.path().join("changing.testarc");
    for (changes, listed) in [(2, true), (100, false)] {
        fs::write(&path, test_archive(&[("-", "file", b"data")])).unwrap();
        let format = Arc::new(ChangingFormat {
            path: path.clone(),
            changes: AtomicU32::new(changes),
            calls: AtomicU32::new(0),
        });
        let vfs = ArchiveVfs::default().with_format(format.clone());
        let result = list(&vfs, &root(&path));
        if listed {
            assert_eq!(result.unwrap().len(), 1);
            assert_eq!(format.calls.load(Ordering::SeqCst), 3);
        } else {
            assert!(
                matches!(&result, Err(VfsError::InvalidArchive { reason, .. }) if reason.contains("changed while indexing")),
                "{result:?}"
            );
            assert_eq!(format.calls.load(Ordering::SeqCst), 5);
        }
    }
}

#[test]
fn indexing_reports_entries_found_through_the_token() {
    let dir = dir();
    let names: Vec<String> = (0..25).map(|i| format!("f{i}.txt")).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let path = dir.path().join("a.zip");
    fs::write(&path, zip_file(&entries)).unwrap();
    let location = root(&path);
    let vfs = ArchiveVfs::default();
    let token = CancelToken::default();
    assert_eq!(token.progress(), 0);
    // A child shares the counter with its parent.
    let child = token.child();
    vfs.read_dir(&location, &child, &mut |_| {}).unwrap();
    assert_eq!(token.progress(), 25);
}

#[test]
fn loading_kind_by_name() {
    assert_eq!(loading_kind("a.zip", true), LoadingKind::Archive);
    assert_eq!(loading_kind("A.TAR.GZ", false), LoadingKind::Archive);
    assert_eq!(loading_kind("disk.vhd", true), LoadingKind::DiskImage);
    assert_eq!(loading_kind("DISK.RAW", false), LoadingKind::Partition);
    assert_eq!(loading_kind("disk.bin", true), LoadingKind::Unknown);
    assert_eq!(loading_kind("disk", true), LoadingKind::Unknown);
    assert_eq!(loading_kind("", true), LoadingKind::Unknown);
}

/// An MBR with one Linux partition, 64 KiB long.
fn mbr_bytes() -> Vec<u8> {
    let mut image = vec![0; 64 * 1024];
    image[446 + 4] = 0x83;
    image[446 + 8..446 + 12].copy_from_slice(&1_u32.to_le_bytes());
    image[446 + 12..446 + 16].copy_from_slice(&100_u32.to_le_bytes());
    image[510] = 0x55;
    image[511] = 0xAA;
    image
}

/// An ISO 9660 image: a primary and a terminator descriptor.
fn iso_bytes() -> Vec<u8> {
    let mut image = vec![0; 40 * 2048];
    for (index, kind) in [(16, 1_u8), (17, 255)] {
        let at = index * 2048;
        image[at] = kind;
        image[at + 1..at + 6].copy_from_slice(b"CD001");
        image[at + 6] = 1;
    }
    image
}

#[test]
fn a_reader_is_probed_like_the_local_file() {
    let dir = dir();
    let squashfs = squashfs_builder::sample();
    let cases: [(&str, Vec<u8>); 15] = [
        ("tool_1.snap", squashfs.clone()),
        ("layer.SFS", squashfs.clone()),
        ("test.snap", b"exports[`renders`] = `text`".to_vec()),
        ("save.sfs", b"hsqs".to_vec()),
        ("root.img", squashfs),
        ("disk.img", mbr_bytes()),
        ("disc.img", iso_bytes()),
        ("text.img", b"plain data".to_vec()),
        ("empty.img", Vec::new()),
        ("disk.raw", mbr_bytes()),
        ("data.bin", mbr_bytes()),
        ("notes.txt", mbr_bytes()),
        ("files.zip", b"not really a zip".to_vec()),
        ("vol.001", mbr_bytes()),
        ("plain.vdi", b"nope".to_vec()),
    ];
    for (name, bytes) in cases {
        let path = dir.path().join(name);
        fs::write(&path, &bytes).unwrap();
        let local = is_archive_file(name, Some(&path));
        let len = bytes.len() as u64;
        let remote = probe_archive_reader(name, &mut Cursor::new(bytes), len);
        assert_eq!(remote, local, "{name}");
        match name {
            "tool_1.snap" | "layer.SFS" | "root.img" => assert!(local, "{name}"),
            "test.snap" | "save.sfs" => assert!(!local, "{name}"),
            _ => {}
        }
    }
    let mut raw = Cursor::new(mbr_bytes());
    assert!(probe_archive_reader("disk.img", &mut raw, 64 * 1024));
    let mut cd = Cursor::new(iso_bytes());
    assert!(probe_archive_reader("disc.img", &mut cd, 40 * 2048));
    let mut text = Cursor::new(b"plain data".to_vec());
    assert!(!probe_archive_reader("text.img", &mut text, 10));
    assert!(!probe_archive_reader("notes.txt", &mut raw, 64 * 1024));
    assert!(needs_content_probe("DISK.IMG"));
    assert!(needs_content_probe("tool.snap"));
    assert!(!needs_content_probe("rootfs.squashfs"));
    assert!(!needs_content_probe("a.zip"));
    assert!(!needs_content_probe("a.txt"));
}

#[test]
fn backslash_separates_only_in_names_of_dos_windows_and_os2_hosts() {
    use zip::System;
    for system in [
        System::Dos,
        System::Os2,
        System::WindowsNTFS,
        System::MVS,
        System::VFAT,
    ] {
        assert!(zip_format::backslash_separates(system), "{system:?}");
    }
    for system in [
        System::Unix,
        System::OsDarwin,
        System::Macintosh,
        System::Amiga,
        System::OpenVMS,
        System::AcornRisc,
        System::BeOS,
        System::Unknown,
    ] {
        assert!(!zip_format::backslash_separates(system), "{system:?}");
    }
}

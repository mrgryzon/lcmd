//! The read-only VFS conformance checks against `ArchiveVfs`, one archive per built-in
//! format family (RAR only when 7-Zip or unrar is installed, 7z only with 7-Zip).
#[path = "support/read_only_conformance.rs"]
mod support;

use std::io::Write;
use std::path::{Path, PathBuf};

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
#[cfg(unix)]
use lcmd_core::vfs::rar;
use lcmd_core::{FsKind, Location, Vfs};

const CONTENTS: &[u8] = b"archive conformance data";

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn tar_bytes() -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_size(0);
    header.set_mode(0o755);
    header.set_username("user").unwrap();
    header.set_cksum();
    tar.append_data(&mut header, "data/", &[][..]).unwrap();
    for (name, data) in [("data/report.txt", CONTENTS), ("implicit/deep/x", b"x")] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_uid(1000);
        header.set_cksum();
        tar.append_data(&mut header, name, data).unwrap();
    }
    tar.into_inner().unwrap()
}

fn zip_bytes() -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.add_directory("data/", SimpleFileOptions::default())
        .unwrap();
    zip.start_file(
        "data/report.txt",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(CONTENTS).unwrap();
    zip.start_file("implicit/deep/x", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"x").unwrap();
    zip.finish().unwrap().into_inner()
}

fn check(vfs: &ArchiveVfs, archive: &Path, file: &str, contents: &[u8], kind: &str) {
    let container = Location::local(archive);
    let root = at(&container, "");
    assert_eq!(vfs.info(&root).kind, FsKind::new(kind.to_owned()));
    support::read_only_info_and_properties(vfs, &root);
    support::read_only_file_io(vfs, &at(&container, file), contents);
    support::read_only_refuses_writes(vfs, &at(&container, file), &at(&container, "new.txt"));
    support::read_only_errors_and_cancellation(
        vfs,
        &root,
        &at(&container, file),
        &at(&container, "missing"),
    );
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn zip_and_tar_family() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let zip = write(dir.path(), "a.zip", &zip_bytes());
    check(&vfs, &zip, "data/report.txt", CONTENTS, "archive/zip");
    let tar = write(dir.path(), "a.tar", &tar_bytes());
    check(&vfs, &tar, "data/report.txt", CONTENTS, "archive/tar");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar_bytes()).unwrap();
    let tgz = write(dir.path(), "a.tar.gz", &gz.finish().unwrap());
    check(&vfs, &tgz, "data/report.txt", CONTENTS, "archive/tar.gz");
    let zst = zstd::stream::encode_all(&tar_bytes()[..], 1).unwrap();
    let tzst = write(dir.path(), "a.tzst", &zst);
    check(&vfs, &tzst, "data/report.txt", CONTENTS, "archive/tar.zst");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(CONTENTS).unwrap();
    let single = write(dir.path(), "report.txt.gz", &gz.finish().unwrap());
    check(&vfs, &single, "report.txt", CONTENTS, "archive/gz");
}

#[cfg(unix)]
#[test]
fn rar_when_a_tool_is_installed() {
    if rar::detect_tools(None).is_empty() {
        eprintln!("skipped: neither 7-Zip nor unrar is installed");
        return;
    }
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../lcmd-formats/tests/fixtures/rar/rar5.rar");
    check(
        &ArchiveVfs::default(),
        &fixture,
        "readme.txt",
        b"hello rar\n",
        "archive/rar",
    );
}

#[cfg(unix)]
#[test]
fn seven_zip_when_a_tool_is_installed() {
    let Some(tool) = lcmd_core::vfs::archive::SevenZipFormat::default()
        .tools()
        .into_iter()
        .next()
    else {
        eprintln!("skipped: 7-Zip is not installed");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir_all(source.join("data")).unwrap();
    std::fs::create_dir_all(source.join("implicit/deep")).unwrap();
    std::fs::write(source.join("data/report.txt"), CONTENTS).unwrap();
    std::fs::write(source.join("implicit/deep/x"), b"x").unwrap();
    let archive = dir.path().join("a.7z");
    let status = std::process::Command::new(&tool.path)
        .current_dir(&source)
        .args(["a", "-bd", "-y", "-t7z", "--"])
        .arg(&archive)
        .args(["data", "implicit/deep/x"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    check(
        &ArchiveVfs::default(),
        &archive,
        "data/report.txt",
        CONTENTS,
        "archive/7z",
    );
}

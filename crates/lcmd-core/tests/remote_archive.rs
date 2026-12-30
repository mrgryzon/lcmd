//! Archives and disk images whose file is a `Remote` location (in the app:
//! `admin:///…` through GIO) are read through the registry's backend for the
//! URI, read-only. Here a test backend serves `test:///<path>` from local
//! files. Also: unreadable image files are reported instead of being taken
//! for plain files.
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../lcmd-formats/tests/support/outlook_builder.rs"]
mod outlook_builder;
#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fat_builder::FatBuilder;
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::{ReadSeek, VfsRegistry, WriteOpts};
use lcmd_core::{
    CancelToken, Entry, FsKind, LocalVfs, Location, ReadOnlyReason, Vfs, VfsCaps, VfsError,
};
use vdisk_builder::MbrDisk;

/// `test:///<path>` read from the local file `<path>` (no escaping: the test
/// names need none). Counts the files it opened.
#[derive(Default)]
struct TestScheme {
    opened: AtomicUsize,
}

fn local(location: &Location) -> Result<Location, VfsError> {
    match location {
        Location::Remote { uri } => uri
            .strip_prefix("test://")
            .map(Location::local)
            .ok_or(VfsError::Unsupported),
        _ => Err(VfsError::Unsupported),
    }
}

impl Vfs for TestScheme {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }
    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        LocalVfs.stat(&local(location)?)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        LocalVfs.open_read(&local(location)?)
    }
    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn remote(path: &Path) -> Location {
    Location::Remote {
        // As in a URI, also on Windows: the name is what follows the last `/`.
        uri: format!("test://{}", path.display().to_string().replace('\\', "/")),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    let mut names: Vec<_> = all
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn zip_bytes() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("docs/readme.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"hello").unwrap();
    zip.finish().unwrap().into_inner()
}

fn vdi_bytes() -> Vec<u8> {
    let floppy = FatBuilder::floppy()
        .file("AUTOEXEC.BAT", b"@echo off\r\n")
        .build()
        .bytes;
    let disk = MbrDisk::new().primary(0x01, 2048, &floppy).build().bytes;
    vdisk_builder::vdi(&disk, 64 * 1024, vdisk_builder::VDI_NORMAL).bytes
}

const FAT_FOLDER: &str = "Partition 1 – FAT12 – 1.41 MiB";

fn registry() -> (VfsRegistry, Arc<TestScheme>) {
    let registry = VfsRegistry::default();
    let scheme = Arc::new(TestScheme::default());
    registry.register_scheme("test", scheme.clone());
    (registry, scheme)
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn archives_in_remote_locations_are_read_through_their_backend() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, scheme) = registry();
    let zip = remote(&write(dir.path(), "files.zip", &zip_bytes()));
    let root = at(&zip, "");
    let archives = registry.resolve(&root);
    assert_eq!(names(archives.as_ref(), &root).unwrap(), ["docs"]);
    assert_eq!(
        read_all(archives.as_ref(), &at(&zip, "docs/readme.txt")),
        b"hello"
    );
    assert!(scheme.opened.load(Ordering::SeqCst) > 0);
    assert_eq!(
        registry.info(&root).kind,
        FsKind::from_static("archive/zip")
    );
}

#[test]
fn messages_in_remote_locations_open_whatever_their_name() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry();
    let text = b"Subject: x\r\nContent-Type: text/plain; charset=iso-8859-1\r\n\r\n\xe9";
    let outlook = outlook_builder::Mapi::default().text(0x1000, "é").file();
    for (name, text) in [
        ("a.eml", &text[..]),
        ("1700000000.M1P2.host,S=60", text),
        ("1700000000.M1P2.host", text),
        ("a.msg", &outlook),
    ] {
        let message = remote(&write(dir.path(), name, text));
        let root = at(&message, "");
        let archives = registry.resolve(&root);
        assert_eq!(
            names(archives.as_ref(), &root).unwrap(),
            ["headers.txt", "message.txt"]
        );
        let body = read_all(archives.as_ref(), &at(&message, "message.txt"));
        assert_eq!(body, "é".as_bytes());
    }
}

#[test]
fn disk_images_in_remote_locations_open_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry();
    let image = remote(&write(dir.path(), "machine.vdi", &vdi_bytes()));
    let root = at(&image, "");
    let archives = registry.resolve(&root);
    assert_eq!(names(archives.as_ref(), &root).unwrap(), [FAT_FOLDER]);
    let partition = at(&image, FAT_FOLDER);
    assert_eq!(
        names(archives.as_ref(), &partition).unwrap(),
        ["AUTOEXEC.BAT"]
    );
    assert_eq!(
        read_all(
            archives.as_ref(),
            &at(&image, &format!("{FAT_FOLDER}/AUTOEXEC.BAT"))
        ),
        b"@echo off\r\n"
    );
    // A FAT partition of a local image can be changed; through another file
    // system it cannot, and says why.
    let info = registry.info(&partition);
    assert!(!info.caps.contains(VfsCaps::WRITE));
    assert!(matches!(info.read_only, Some(ReadOnlyReason::Image(_))));
    assert!(
        archives
            .create_dir(&at(&image, &format!("{FAT_FOLDER}/NEW")))
            .is_err()
    );
}

/// A UDF bridge whose ISO 9660 tree is a stub (Windows installation discs) is
/// read by 7-Zip, which needs a local file: a remote one says so instead of
/// showing the stub.
#[test]
fn remote_stub_bridges_ask_for_a_local_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry();
    let name = "udf-bridge-stub.iso";
    let image = remote(&write(
        dir.path(),
        name,
        &fixtures::decompressed("disc", name),
    ));
    let root = at(&image, "");
    let archives = registry.resolve(&root);
    let error = names(archives.as_ref(), &root).unwrap_err().to_string();
    assert!(
        error.contains("can only be opened from local folders"),
        "{error}"
    );
    // A complete bridge is read through the backend.
    let name = "udf-bridge.iso";
    let image = remote(&write(
        dir.path(),
        name,
        &fixtures::decompressed("disc", name),
    ));
    let root = at(&image, "");
    assert_eq!(
        names(archives.as_ref(), &root).unwrap(),
        ["README.TXT", "boot", "efi", "sources"]
    );
}

#[test]
fn a_changed_remote_archive_is_indexed_again() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry();
    let path = write(dir.path(), "files.zip", &zip_bytes());
    let zip = remote(&path);
    let root = at(&zip, "");
    let archives = registry.resolve(&root);
    assert_eq!(names(archives.as_ref(), &root).unwrap(), ["docs"]);
    let mut other = zip::ZipWriter::new(Cursor::new(Vec::new()));
    other
        .start_file(
            "other-and-longer-name.txt",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    std::fs::write(&path, other.finish().unwrap().into_inner()).unwrap();
    assert_eq!(
        names(archives.as_ref(), &root).unwrap(),
        ["other-and-longer-name.txt"]
    );
}

#[test]
fn remote_archives_without_a_backend_are_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let registry = VfsRegistry::default();
    let zip = remote(&write(dir.path(), "files.zip", &zip_bytes()));
    let root = at(&zip, "");
    assert!(matches!(
        names(registry.resolve(&root).as_ref(), &root),
        Err(VfsError::Unsupported)
    ));
}

#[cfg(unix)]
#[test]
fn unreadable_images_are_not_taken_for_plain_files() {
    use lcmd_core::vfs::archive::{is_archive_file, probe_archive_file};
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let image = write(dir.path(), "machine.vdi", &vdi_bytes());
    let zip = write(dir.path(), "files.zip", &zip_bytes());
    let text = write(dir.path(), "notes.txt", b"text");
    for path in [&image, &zip, &text] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    if std::fs::File::open(&image).is_ok() {
        // Running as root: nothing is unreadable.
        return;
    }
    // Before: an unreadable disk image was a plain file.
    assert!(!is_archive_file("machine.vdi", Some(&image)));
    let error = probe_archive_file("machine.vdi", Some(&image)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    // Archives are known by name; other names are not read at all.
    assert!(probe_archive_file("files.zip", Some(&zip)).unwrap());
    assert!(!probe_archive_file("notes.txt", Some(&text)).unwrap());
    // Opening it says why it cannot be browsed.
    let vfs = lcmd_core::vfs::ArchiveVfs::default();
    for (path, name) in [(&image, "machine.vdi"), (&zip, "files.zip")] {
        let result = names(&vfs, &at(&Location::local(path), ""));
        assert!(
            result.as_ref().is_err_and(VfsError::is_permission_denied),
            "{name}: {result:?}"
        );
    }
    for path in [&image, &zip, &text] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(probe_archive_file("machine.vdi", Some(&image)).unwrap());
}

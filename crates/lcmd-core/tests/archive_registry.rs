//! The archive file systems as the `VfsRegistry` serves them: nested archives,
//! the `archives.enabled` setting, the file-system info and formats added to the
//! registry. (The formats themselves are tested in `lcmd-formats`, through
//! `ArchiveVfs` alone.)

use std::borrow::Cow;
use std::fs;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::archive::{
    ArchiveAccess, ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
};
use lcmd_core::{ArchivesConfig, CancelToken, FsKind, Location, VfsError};
use lcmd_core::{ReadOnlyReason, VfsCaps, VfsRegistry};
use zip::write::SimpleFileOptions;

fn dir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap()
}

fn member(container: &Location, path: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(path.into()),
    }
}

fn root(path: &std::path::Path) -> Location {
    member(&Location::local(path), "")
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
fn the_registry_resolves_archives_nested_in_archives() {
    let dir = dir();
    let nested = zip_file(&[("文.txt", b"abcdef")]);
    let tar = tar_file(&[("folder/inner.zip", &nested), ("folder/empty", b"")]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar).unwrap();
    for (name, bytes) in [("a.tar", tar), ("a.tar.gz", gz.finish().unwrap())] {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        let registry = VfsRegistry::default();
        let archive_root = root(&path);
        let vfs = registry.resolve(&archive_root);
        assert!(vfs.capabilities().contains(VfsCaps::READ));
        // TAR archives are not changed in place.
        assert_eq!(
            vfs.info(&archive_root).read_only,
            Some(ReadOnlyReason::Format)
        );
        let mut entries = Vec::new();
        vfs.read_dir(&archive_root, &CancelToken::default(), &mut |batch| {
            entries.extend(batch);
        })
        .unwrap();
        assert_eq!(entries[0].name, "folder");
        let inner = member(&Location::local(&path), "folder/inner.zip");
        let nested_file = member(&inner, "文.txt");
        let mut reader = registry
            .resolve(&nested_file)
            .open_read(&nested_file)
            .unwrap();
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
fn archives_can_be_switched_off_in_the_registry() {
    let dir = dir();
    let direct = dir.path().join("direct.tar");
    fs::write(&direct, tar_file(&[("a", b"123")])).unwrap();
    let config = ArchivesConfig {
        enabled: false,
        ..ArchivesConfig::default()
    };
    let registry = VfsRegistry::with_archives_config(config);
    assert!(
        registry
            .resolve(&root(&direct))
            .stat(&root(&direct))
            .is_err()
    );
}

#[test]
fn the_registry_answers_with_the_info_of_the_archive_file_system() {
    let dir = dir();
    let zip = dir.path().join("a.zip");
    fs::write(&zip, zip_file(&[("x", b"y")])).unwrap();
    assert_eq!(
        VfsRegistry::default().info(&root(&zip)).kind,
        FsKind::from_static("archive/zip")
    );
}

/// A format of files that start with `TESTARC\n`, holding one member `a`.
struct TestFormat;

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
    fn index(
        &self,
        _input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let size = builder.archive_size();
        let member = Member {
            offset: 8,
            ..Member::file(size - 8)
        };
        builder.add(b"a", member, size)
    }
    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        _context: &OpenContext<'_>,
    ) -> std::io::Result<Box<dyn Read + Send>> {
        let mut reader = input.into_reader().unwrap();
        reader.seek(SeekFrom::Start(member.offset))?;
        Ok(Box::new(reader.take(member.size)))
    }
    fn access(&self) -> ArchiveAccess {
        ArchiveAccess::Reader
    }
}

#[test]
fn the_registry_keeps_added_formats_when_the_configuration_changes() {
    let dir = dir();
    let path = dir.path().join("custom.testarc");
    fs::write(&path, b"TESTARC\nhello").unwrap();
    let registry = VfsRegistry::default();
    registry.add_archive_format(Arc::new(TestFormat));
    registry.set_archives_config(ArchivesConfig::default());
    assert!(registry.archives().is_archive_name("a.testarc"));
    assert_eq!(
        registry.info(&root(&path)).kind,
        FsKind::from_static("archive/test")
    );
}

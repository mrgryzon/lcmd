//! Mailboxes in one file through `ArchiveVfs`: which files count as mailboxes, their
//! messages and what is in those, inside other archives and on another file system, and
//! the jobs and the search that read them. The mailboxes are made here.

#[path = "support/read_only_conformance.rs"]
mod support;

use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::search::{ContentQuery, SearchEncoding, SearchEvent, SearchQuery, Searcher};
use lcmd_core::vfs::archive::{
    is_archive_file, is_archive_name, is_mailbox_file, may_be_mailbox, needs_content_probe,
    probe_archive_file, probe_archive_reader,
};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{
    ArchivesConfig, BasicPlatform, CancelToken, Copy, Location, ReadOnlyReason, TestArchive,
    Unpack, Vfs, VfsError,
};

const FIRST: &[u8] = b"From: Ann <ann@example.org>\n\
Subject: Picture\n\
Date: Tue, 14 Nov 2023 23:13:20 +0100\n\
Content-Type: multipart/mixed; boundary=b\n\
\n\
--b\n\
Content-Type: text/plain; charset=iso-8859-1\n\
\n\
Sch\xf6ne Gr\xfc\xdfe\n\
--b\n\
Content-Type: image/png; name=a.png\n\
Content-Transfer-Encoding: base64\n\
\n\
iVBORw0KGgo=\n\
--b--\n";
const SECOND: &[u8] =
    b"From: Bob <bob@example.org>\nSubject: Re: Picture\n\n>From here on: a secret word\n";

const NAMES: [&str; 3] = [
    "2023-11-14 22.13.20 Ann - Picture.eml",
    "2023-11-15 08.00.00 Bob - Re_ Picture (2).eml",
    "2023-11-15 08.00.00 Bob - Re_ Picture.eml",
];

fn mailbox() -> Vec<u8> {
    let mut data = Vec::new();
    for (line, message) in [
        ("From ann@example.org Tue Nov 14 22:20:00 2023\n", FIRST),
        ("From bob@example.org Wed Nov 15 08:00:00 2023\n", SECOND),
        ("From bob@example.org Wed Nov 15 08:00:00 2023\n", SECOND),
    ] {
        data.extend_from_slice(line.as_bytes());
        data.extend_from_slice(message);
        data.push(b'\n');
    }
    data
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn names(vfs: &dyn Vfs, container: &Location) -> Result<Vec<String>, VfsError> {
    let mut names = Vec::new();
    vfs.read_dir(&at(container, ""), &CancelToken::default(), &mut |chunk| {
        names.extend(
            chunk
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })?;
    names.sort();
    Ok(names)
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut contents = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut contents)
        .unwrap();
    contents
}

fn check(vfs: &dyn Vfs, container: &Location) {
    assert_eq!(names(vfs, container).unwrap(), NAMES);
    let first = at(container, NAMES[0]);
    assert_eq!(read(vfs, &first), FIRST);
    assert_eq!(read(vfs, &at(container, NAMES[1])), SECOND);
    let entry = vfs.stat(&first).unwrap();
    assert_eq!(entry.size, Some(FIRST.len() as u64));
    assert_eq!(
        entry.modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );
    // A message opens again.
    assert_eq!(
        names(vfs, &first).unwrap(),
        ["a.png", "headers.txt", "message.txt"]
    );
    assert_eq!(read(vfs, &at(&first, "a.png")), b"\x89PNG\r\n\x1a\n");
    assert_eq!(
        read(vfs, &at(&first, "message.txt")),
        "Schöne Grüße".as_bytes()
    );
}

fn zip_of(name: &str, contents: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(contents).unwrap();
    zip.finish().unwrap().into_inner()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    out.write_all(data).unwrap();
    out.finish().unwrap()
}

#[test]
fn mailboxes_open_as_folders_of_messages() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for name in ["ann", "Sent.mbox", "old.mbx"] {
        let path = dir.path().join(name);
        std::fs::write(&path, mailbox()).unwrap();
        check(&vfs, &Location::local(&path));
        assert_eq!(std::fs::read(&path).unwrap(), mailbox(), "never changed");
    }
    // In another archive, and compressed.
    let zip = dir.path().join("mail.zip");
    std::fs::write(&zip, zip_of("mail/ann", &mailbox())).unwrap();
    check(&vfs, &at(&Location::local(&zip), "mail/ann"));
    let packed = dir.path().join("Sent.mbox.gz");
    std::fs::write(&packed, gzip(&mailbox())).unwrap();
    let packed = Location::local(&packed);
    assert_eq!(names(&vfs, &packed).unwrap(), ["Sent.mbox"]);
    check(&vfs, &at(&packed, "Sent.mbox"));
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Sent");
    std::fs::write(&path, mailbox()).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let (root, file) = (at(&container, ""), at(&container, NAMES[0]));
    support::read_only_info_and_properties(&vfs, &root);
    support::read_only_file_io(&vfs, &file, FIRST);
    support::read_only_refuses_writes(&vfs, &file, &at(&container, "new.txt"));
    support::read_only_errors_and_cancellation(&vfs, &root, &file, &at(&container, "missing"));
    let info = vfs.info(&root);
    assert_eq!(info.kind.as_str(), "archive/mbox");
    assert_eq!(info.read_only, Some(ReadOnlyReason::Format));
}

#[test]
fn only_mailboxes_are_taken_for_mailboxes() {
    let dir = tempfile::tempdir().unwrap();
    let is = |path: &Path| {
        let name = path.file_name().unwrap().to_string_lossy();
        let found = is_archive_file(&name, Some(path));
        assert_eq!(probe_archive_file(&name, Some(path)).unwrap(), found);
        assert_eq!(is_mailbox_file(path), found, "{name}");
        found
    };
    let write = |name: &str, data: &[u8]| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        path
    };
    let text = b"From Monday on we meet at 10:00.\nPlace: the office\n";
    for name in ["ann", "a.mbox", "a.MBX", "mail/ann.smith"] {
        assert!(is(&write(name, &mailbox())), "{name}");
        assert!(!is(&write(name, text)), "{name}");
        assert!(!is(&write(name, b"")), "{name}");
        assert!(!is_archive_name(name));
    }
    // These names say that it is something else; "Browse inside" looks at any file.
    for name in ["ann.smith", "notes.txt"] {
        let path = write(name, &mailbox());
        assert!(!is(&path), "{name}");
        let archives = ArchiveVfs::default();
        let recognises = |data: &[u8]| {
            std::fs::write(&path, data).unwrap();
            archives.recognises(&Location::local(&path), &CancelToken::default())
        };
        assert!(recognises(&mailbox()).unwrap());
        assert!(!recognises(text).unwrap());
    }
    for (name, data, found) in [
        ("a.mbox", mailbox(), true),
        ("ann", mailbox(), true),
        ("ann", text.to_vec(), false),
        ("ann.txt", mailbox(), false),
    ] {
        let len = data.len() as u64;
        assert_eq!(
            probe_archive_reader(name, &mut Cursor::new(data), len),
            found
        );
    }
    // Only the names that say it are asked about on a server or shown as "may be".
    assert!(needs_content_probe("a.mbox") && !needs_content_probe("ann"));
    assert!(may_be_mailbox("ann", None) && !may_be_mailbox("ann.smith", Some("docs")));
    // What cannot be read opens only with such a name, so that the panel says why.
    let missing = |name: &str| probe_archive_file(name, Some(&dir.path().join("x").join(name)));
    assert!(missing("a.mbox").is_err());
    assert!(!missing("ann").unwrap());
    // Not a file: never opened.
    std::fs::create_dir(dir.path().join("Folder")).unwrap();
    assert!(!is(&dir.path().join("Folder")));
}

fn await_job(operation: impl Operation + 'static) -> Outcome {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            return outcome;
        }
    }
}

#[test]
fn jobs_read_mailboxes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Sent");
    std::fs::write(&path, mailbox()).unwrap();
    assert_eq!(await_job(TestArchive::new(path.clone())), Outcome::Ok);
    let target = dir.path().join("out");
    assert_eq!(await_job(Unpack::new(&path, &target)), Outcome::Ok);
    assert_eq!(std::fs::read(target.join(NAMES[0])).unwrap(), FIRST);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), NAMES.len());
    // A message, and an attachment of one.
    let container = Location::local(&path);
    let target = dir.path().join("copied");
    std::fs::create_dir(&target).unwrap();
    for source in [
        at(&container, NAMES[1]),
        at(&at(&container, NAMES[0]), "a.png"),
    ] {
        assert_eq!(
            await_job(Copy::new(vec![source], Location::local(&target))),
            Outcome::Ok
        );
    }
    assert_eq!(std::fs::read(target.join(NAMES[1])).unwrap(), SECOND);
    assert_eq!(
        std::fs::read(target.join("a.png")).unwrap(),
        b"\x89PNG\r\n\x1a\n"
    );
    assert_eq!(std::fs::read(&path).unwrap(), mailbox(), "never changed");
}

#[test]
fn search_looks_into_the_messages() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Sent"), mailbox()).unwrap();
    std::fs::write(dir.path().join("a.zip"), zip_of("a.mbox", &mailbox())).unwrap();
    // Named like mailboxes, and no errors.
    std::fs::write(dir.path().join("README"), "Schöne Grüße").unwrap();
    std::fs::write(dir.path().join("b.zip"), zip_of("b.mbox", b"text")).unwrap();
    let query = SearchQuery {
        roots: vec![Location::local(dir.path())],
        search_in_archives: true,
        content: Some(ContentQuery::Text {
            needle: "Schöne Grüße".to_owned(),
            case_sensitive: true,
            whole_word: false,
            encoding: SearchEncoding::Auto,
        }),
        ..SearchQuery::default()
    };
    let mut hits = Vec::new();
    Searcher
        .search(&query, &CancelToken::default(), |event| match event {
            SearchEvent::Hit(hit) => hits.push(hit.location),
            SearchEvent::Diagnostic(diagnostic) => panic!("{diagnostic:?}"),
            SearchEvent::Progress(_) => {}
        })
        .unwrap();
    for container in [
        Location::local(dir.path().join("Sent")),
        at(&Location::local(dir.path().join("a.zip")), "a.mbox"),
    ] {
        let text = at(&at(&container, NAMES[0]), "message.txt");
        assert!(hits.contains(&text), "{hits:?}");
    }
    assert!(hits.contains(&Location::local(dir.path().join("README"))));
}

#[test]
fn a_mailbox_that_grows_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ann");
    std::fs::write(&path, mailbox()).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    assert_eq!(names(&vfs, &container).unwrap().len(), 3);
    let mut open = vfs.open_read(&at(&container, NAMES[0])).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(b"From c Thu Nov 16 08:00:00 2023\nSubject: new\n\nx\n\n")
        .unwrap();
    drop(file);
    // Never bytes of another message.
    assert!(open.read(&mut [0; 10]).is_err());
    assert_eq!(names(&vfs, &container).unwrap().len(), 4);
    assert_eq!(read(&vfs, &at(&container, NAMES[0])), FIRST);
    let added = "2023-11-16 08.00.00 (no sender) - new.eml";
    assert_eq!(read(&vfs, &at(&container, added)), b"Subject: new\n\nx\n");
}

#[test]
fn what_is_too_much_is_left_out_and_said() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ann");
    std::fs::write(&path, mailbox()).unwrap();
    let container = Location::local(&path);
    let limited = |max_entries| {
        ArchiveVfs::new(ArchivesConfig {
            max_entries,
            ..ArchivesConfig::default()
        })
    };
    let vfs = limited(4);
    assert_eq!(names(&vfs, &container).unwrap(), NAMES);
    let vfs = limited(2);
    assert_eq!(names(&vfs, &container).unwrap(), [NAMES[0], "omitted.txt"]);
    let note = String::from_utf8(read(&vfs, &at(&container, "omitted.txt"))).unwrap();
    assert!(
        note.starts_with("2 messages of this mailbox are not shown"),
        "{note}"
    );
    assert_eq!(read(&vfs, &at(&container, NAMES[0])), FIRST);
}

#[cfg(unix)]
mod server {
    use std::io::{Seek, SeekFrom};

    use lcmd_core::Entry;
    use lcmd_core::vfs::{LocalVfs, ReadSeek, VfsCaps, WriteOpts};

    use super::*;

    /// A server that counts the bytes read of its files.
    struct Server(std::sync::atomic::AtomicU64);

    struct Counted(Box<dyn ReadSeek + Send>, Arc<Server>);

    impl Read for Counted {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let count = self.0.read(buffer)?;
            let read = &self.1.0;
            read.fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
            Ok(count)
        }
    }

    impl Seek for Counted {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(position)
        }
    }

    struct Remote(Arc<Server>);

    fn local(location: &Location) -> Location {
        let Location::Remote { uri } = location else {
            panic!("{location}");
        };
        Location::local(uri.strip_prefix("test://").unwrap())
    }

    impl Vfs for Remote {
        fn capabilities(&self) -> VfsCaps {
            VfsCaps::READ
        }
        fn read_dir(
            &self,
            _: &Location,
            _: &CancelToken,
            _: &mut dyn FnMut(Vec<Entry>),
        ) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
        fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
            LocalVfs.stat(&local(location))
        }
        fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
            let file = LocalVfs.open_read(&local(location))?;
            Ok(Box::new(Counted(file, self.0.clone())))
        }
        fn open_write(
            &self,
            _: &Location,
            _: WriteOpts,
        ) -> Result<Box<dyn Write + Send>, VfsError> {
            Err(VfsError::Unsupported)
        }
        fn create_dir(&self, _: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
        fn remove(&self, _: &Location, _: bool) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
        fn rename(&self, _: &Location, _: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
    }

    /// On a server: the file is read once for the list, and of a message only that.
    #[test]
    fn a_mailbox_on_a_server_is_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ann");
        let mut data = mailbox();
        for _ in 0..2000 {
            data.extend_from_slice(b"From c Thu Nov 16 08:00:00 2023\nSubject: more\n\n");
            data.extend_from_slice(&[b'x'; 2000]);
            data.extend_from_slice(b"\n\n");
        }
        std::fs::write(&path, &data).unwrap();
        let server = Arc::new(Server(0.into()));
        let read_bytes = || server.0.swap(0, std::sync::atomic::Ordering::Relaxed);
        let registry = VfsRegistry::default();
        registry.register_scheme("test", Arc::new(Remote(server.clone())));
        let container = Location::Remote {
            uri: format!("test://{}", path.display()),
        };
        let archives = registry.archives();
        let cancel = CancelToken::default();
        assert!(archives.is_mailbox(&container, &cancel).unwrap());
        assert!(read_bytes() <= 4096);
        assert_eq!(names(archives.as_ref(), &container).unwrap().len(), 2003);
        let listed = read_bytes();
        assert!(listed < data.len() as u64 + 100_000, "{listed}");
        let last = at(
            &container,
            "2023-11-16 08.00.00 (no sender) - more (2000).eml",
        );
        assert_eq!(read(archives.as_ref(), &last).len(), 16 + 2000);
        assert!(read_bytes() < 10_000);
        check_first(archives.as_ref(), &container);
    }

    fn check_first(vfs: &dyn Vfs, container: &Location) {
        let first = at(container, NAMES[0]);
        assert_eq!(read(vfs, &at(&first, "a.png")), b"\x89PNG\r\n\x1a\n");
    }
}

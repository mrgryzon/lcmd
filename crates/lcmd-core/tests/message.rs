//! E-mail messages through `ArchiveVfs`: `.eml` files and the files of a Maildir as a
//! mail server stores them (also compressed), which files count as messages, inside
//! other archives and on another file system, and the jobs and the search that read
//! them. The messages are made here.

#[path = "support/read_only_conformance.rs"]
mod support;

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::search::{ContentQuery, SearchEncoding, SearchEvent, SearchQuery, Searcher};
use lcmd_core::vfs::archive::{
    is_archive_file, is_archive_name, is_message_content, is_outside_maildir, is_unmarked_message,
    needs_content_probe, probe_archive_file, probe_archive_reader,
};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{
    ArchivesConfig, BasicPlatform, CancelToken, Copy, Location, ReadOnlyReason, TestArchive,
    Unpack, Vfs, VfsError,
};

const MARKED: &str = "1700000000.M1P2.host,S=1234:2,S";
const UNMARKED: &str = "1700000001.M1P3.host";

const MESSAGE: &[u8] = b"Return-Path: <ann@example.org>\r\n\
Subject: =?iso-8859-1?q?Gr=FC=DFe?=\r\n\
Date: Tue, 14 Nov 2023 23:13:20 +0100\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=b\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain; charset=iso-8859-1\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Sch=F6ne Gr=FC=DFe\r\n\
--b\r\n\
Content-Type: text/html; charset=iso-8859-1\r\n\
\r\n\
<meta charset=iso-8859-1>\xfc\r\n\
--b\r\n\
Content-Type: application/octet-stream; name=\"message.txt\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
AAH/\r\n\
--b\r\n\
Content-Type: message/rfc822\r\n\
\r\n\
Subject: inner\r\n\
\r\n\
A secret word\r\n\
--b--\r\n";

const NAMES: [&str; 5] = [
    "headers.txt",
    "inner.eml",
    "message (2).txt",
    "message.html",
    "message.txt",
];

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

fn check_message(vfs: &dyn Vfs, container: &Location) {
    assert_eq!(names(vfs, container).unwrap(), NAMES);
    let read = |name: &str| read(vfs, &at(container, name));
    assert_eq!(read("message.txt"), "Schöne Grüße".as_bytes());
    assert_eq!(read("message.html"), "<meta charset=utf-8>ü".as_bytes());
    assert_eq!(read("message (2).txt"), [0, 1, 255]);
    assert_eq!(read("inner.eml"), b"Subject: inner\r\n\r\nA secret word");
    let headers = String::from_utf8(read("headers.txt")).unwrap();
    assert!(headers.contains("Subject: Grüße\n"), "{headers}");
    let entry = vfs.stat(&at(container, "message.txt")).unwrap();
    assert_eq!(
        entry.modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );
}

fn packed(codec: &str, data: &[u8]) -> Vec<u8> {
    match codec {
        "gzip" => {
            let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        }
        "bzip2" => {
            let mut out = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        }
        "xz" => {
            let mut out = liblzma::write::XzEncoder::new(Vec::new(), 1);
            out.write_all(data).unwrap();
            out.finish().unwrap()
        }
        "zstd" => zstd::encode_all(data, 1).unwrap(),
        // As Dovecot writes it, with chunks of literals only.
        "lz4" => {
            let mut out = b"Dovecot-LZ4\x0d\x2a\x9b\xc5\0\x01\0\0".to_vec();
            for chunk in data.chunks(200) {
                let mut block = vec![0xF0, u8::try_from(chunk.len().max(15) - 15).unwrap()];
                if chunk.len() < 15 {
                    block = vec![u8::try_from(chunk.len()).unwrap() << 4];
                }
                block.extend_from_slice(chunk);
                out.extend_from_slice(&u32::try_from(block.len()).unwrap().to_be_bytes());
                out.extend_from_slice(&block);
            }
            out
        }
        other => panic!("{other}"),
    }
}

/// A Maildir with the message under both kinds of names; the folder `cur`.
fn maildir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let cur = dir.path().join(".Archive/cur");
    std::fs::create_dir_all(&cur).unwrap();
    std::fs::write(cur.join(file_name(MARKED)), MESSAGE).unwrap();
    std::fs::write(cur.join(UNMARKED), MESSAGE).unwrap();
    (dir, cur)
}

/// `name` as this system can store it.
fn file_name(name: &str) -> String {
    if cfg!(windows) {
        name.replace(':', ";")
    } else {
        name.to_owned()
    }
}

#[test]
fn messages_open_as_their_mail_server_stores_them() {
    let (_dir, cur) = maildir();
    let vfs = ArchiveVfs::default();
    for name in [&file_name(MARKED), UNMARKED] {
        let container = Location::local(cur.join(name));
        check_message(&vfs, &container);
        // An attached message opens again.
        let inner = at(&container, "inner.eml");
        assert_eq!(names(&vfs, &inner).unwrap(), ["headers.txt", "message.txt"]);
        assert_eq!(read(&vfs, &at(&inner, "message.txt")), b"A secret word");
    }
    for codec in ["gzip", "bzip2", "xz", "zstd", "lz4"] {
        let path = cur.join(file_name(&format!("170000000{}.M1P2.host:2,", codec.len())));
        std::fs::write(&path, packed(codec, MESSAGE)).unwrap();
        assert!(is_archive_file(
            &path.file_name().unwrap().to_string_lossy(),
            Some(&path)
        ));
        check_message(&vfs, &Location::local(&path));
        // Damaged in the middle, or cut: an error, never half a message.
        let mut short = packed(codec, MESSAGE);
        short.truncate(short.len() - 9);
        std::fs::write(&path, short).unwrap();
        assert!(names(&vfs, &Location::local(&path)).is_err(), "{codec}");
        // Compressed, but no message.
        std::fs::write(&path, packed(codec, b"only text")).unwrap();
        let error = names(&vfs, &Location::local(&path)).unwrap_err();
        assert!(
            error.to_string().contains("not an e-mail message"),
            "{error}"
        );
    }
    let path = cur.join(UNMARKED);
    std::fs::write(&path, b"CRYPTED\x03\x07\x02\0\0rubbish").unwrap();
    let error = names(&vfs, &Location::local(&path)).unwrap_err();
    assert!(error.to_string().contains("mail_crypt"), "{error}");
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.eml");
    std::fs::write(&path, MESSAGE).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let (root, file) = (at(&container, ""), at(&container, "message.txt"));
    support::read_only_info_and_properties(&vfs, &root);
    support::read_only_file_io(&vfs, &file, "Schöne Grüße".as_bytes());
    support::read_only_refuses_writes(&vfs, &file, &at(&container, "new.txt"));
    support::read_only_errors_and_cancellation(&vfs, &root, &file, &at(&container, "missing"));
    let info = vfs.info(&root);
    assert_eq!(info.kind.as_str(), "archive/message");
    assert_eq!(info.read_only, Some(ReadOnlyReason::Format));
    assert_eq!(std::fs::read(&path).unwrap(), MESSAGE);
}

#[test]
fn only_messages_are_taken_for_messages() {
    let (dir, cur) = maildir();
    let marked = file_name(MARKED);
    assert!(is_archive_name("a.eml") && is_archive_name(&marked));
    assert!(!is_archive_name(UNMARKED) && needs_content_probe(UNMARKED));
    assert!(!needs_content_probe("notes") && !needs_content_probe("notes.txt"));
    let is = |path: &Path| {
        let name = path.file_name().unwrap().to_string_lossy();
        let found = is_archive_file(&name, Some(path));
        assert_eq!(probe_archive_file(&name, Some(path)).unwrap(), found);
        found
    };
    assert!(is(&cur.join(&marked)) && is(&cur.join(UNMARKED)));
    assert!(is_unmarked_message(&cur.join(UNMARKED)));

    // The same rule for a caller that has read the start of the file.
    for (name, folder) in [(UNMARKED, "cur"), (&marked, "docs"), ("a.eml", "docs")] {
        assert!(is_message_content(name, Some(folder), MESSAGE), "{name}");
    }
    assert!(!is_message_content(UNMARKED, Some("docs"), MESSAGE));
    assert!(!is_message_content(UNMARKED, None, MESSAGE));
    assert!(!is_message_content("notes", Some("cur"), MESSAGE));
    assert!(!is_message_content(UNMARKED, Some("cur"), b"only text"));

    // Texts that start like a message, outside of a Maildir.
    let text = b"Subject: things to do\n\nmilk\n";
    for name in ["notes", "notes.txt", UNMARKED, "1700000000.backup.txt"] {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        assert!(!is(&path), "{name}");
        assert!(!is_unmarked_message(&path));
        assert_eq!(
            is_outside_maildir(name, Some("docs")),
            name.starts_with('1')
        );
    }
    // Other files of a Maildir, and texts named like messages.
    for name in ["dovecot-uidlist", "1700000009.M1P2.host", "x.eml"] {
        let path = cur.join(name);
        std::fs::write(&path, b"3 V1 N2\n").unwrap();
        assert!(!is(&path), "{name}");
        let mut file = std::fs::File::open(&path).unwrap();
        assert!(!probe_archive_reader(name, &mut file, 8));
    }
    // What cannot be read is opened, so that the panel says why.
    let missing = cur.join("1700000010.M1P2.host");
    assert!(probe_archive_file("1700000010.M1P2.host", Some(&missing)).is_err());
}

/// Archives and images named after a time are not messages, in any folder.
#[test]
fn archives_named_after_a_time_stay_archives() {
    let (dir, cur) = maildir();
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o644);
    tar.append_data(&mut header, "docs/a.txt", &b"text"[..])
        .unwrap();
    let tar_gz = packed("gzip", &tar.into_inner().unwrap());
    // A partition table with one partition, and an ISO 9660 image without files.
    let mut disk = vec![0; 64 * 1024];
    disk[446 + 4] = 0x83;
    disk[446 + 8] = 1;
    disk[446 + 12] = 64;
    disk[510..512].copy_from_slice(&[0x55, 0xaa]);
    let mut iso = vec![0; 40 * 2048];
    for (sector, kind) in [(16, 1), (17, 255)] {
        iso[sector * 2048] = kind;
        iso[sector * 2048 + 1..sector * 2048 + 7].copy_from_slice(b"CD001\x01");
    }
    let vfs = ArchiveVfs::default();
    for folder in [dir.path(), &cur] {
        for (name, contents) in [
            ("1700000000.backup.tar.gz", tar_gz.clone()),
            ("1700000000.site.zip", zip_of("docs/a.txt", b"text")),
            ("1700000000.db.gz", packed("gzip", b"text")),
            ("1700000000.disk.img", disk.clone()),
            ("1700000000.x.iso", iso.clone()),
            (
                "1700000000.part.7z.001",
                b"7z\xbc\xaf\x27\x1c\0\x04".to_vec(),
            ),
        ] {
            let path = folder.join(name);
            std::fs::write(&path, &contents).unwrap();
            assert!(is_archive_file(name, Some(&path)), "{}", path.display());
            assert!(probe_archive_file(name, Some(&path)).unwrap(), "{name}");
            assert!(!is_outside_maildir(name, Some("docs")), "{name}");
            // Without the folder, volumes are not known.
            if !name.ends_with(".001") {
                let size = contents.len() as u64;
                let mut reader = Cursor::new(contents);
                assert!(probe_archive_reader(name, &mut reader, size), "{name}");
            }
        }
        for (name, listed) in [
            ("1700000000.backup.tar.gz", "docs"),
            ("1700000000.site.zip", "docs"),
            ("1700000000.db.gz", "1700000000.db"),
        ] {
            let container = Location::local(folder.join(name));
            assert_eq!(names(&vfs, &container).unwrap(), [listed], "{name}");
        }
        let archive = folder.join("1700000000.backup.tar.gz");
        assert_eq!(await_job(TestArchive::new(archive.clone())), Outcome::Ok);
        let target = folder.join("unpacked");
        assert_eq!(await_job(Unpack::new(&archive, &target)), Outcome::Ok);
        assert_eq!(std::fs::read(target.join("docs/a.txt")).unwrap(), b"text");
    }
}

/// A name without a known ending does not tell: the compressed contents do.
#[test]
fn compressed_files_named_like_messages_are_told_by_their_contents() {
    let (dir, cur) = maildir();
    let vfs = ArchiveVfs::default();
    // Longer than what is looked at, and not easy to compress.
    let mut seed = 1_u32;
    let noise: String = std::iter::repeat_with(|| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        char::from(b'!' + u8::try_from(seed >> 24).unwrap() % 90)
    })
    .take(3_000_000)
    .collect();
    let message = [MESSAGE, noise.as_bytes()].concat();
    for codec in ["gzip", "bzip2", "xz", "zstd"] {
        for folder in [dir.path(), &cur] {
            let path = folder.join("1700000002.backup.server");
            let container = Location::local(&path);
            std::fs::write(&path, packed(codec, noise.as_bytes())).unwrap();
            assert!(!is_archive_file("1700000002.backup.server", Some(&path)));
            assert_eq!(names(&vfs, &container).unwrap().len(), 1, "{codec}");
            std::fs::write(&path, packed(codec, &message)).unwrap();
            assert_eq!(names(&vfs, &container).unwrap(), NAMES, "{codec}");
            assert_eq!(
                is_archive_file("1700000002.backup.server", Some(&path)),
                folder == cur
            );
        }
    }
}

fn zip_of(name: &str, contents: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(contents).unwrap();
    zip.finish().unwrap().into_inner()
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
        }) = receiver.recv_timeout(Duration::from_secs(30))
            && event_id == id
        {
            return outcome;
        }
    }
}

#[test]
fn jobs_read_messages() {
    let (dir, cur) = maildir();
    let out = dir.path().join("out");
    for name in [&file_name(MARKED), UNMARKED] {
        let archive = cur.join(name);
        assert_eq!(await_job(TestArchive::new(archive.clone())), Outcome::Ok);
        let target = out.join(name);
        assert_eq!(await_job(Unpack::new(&archive, &target)), Outcome::Ok);
        assert_eq!(
            std::fs::read(target.join("message (2).txt")).unwrap(),
            [0, 1, 255]
        );
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), NAMES.len());
        assert_eq!(std::fs::read(&archive).unwrap(), MESSAGE, "never changed");
    }
    // Copied out of a message in a message in a ZIP archive.
    let zip = dir.path().join("mail.zip");
    std::fs::write(&zip, zip_of("cur/a.eml", MESSAGE)).unwrap();
    let message = at(&Location::local(&zip), "cur/a.eml");
    check_message(&ArchiveVfs::default(), &message);
    let inner = at(&at(&message, "inner.eml"), "message.txt");
    let target = dir.path().join("copied");
    std::fs::create_dir(&target).unwrap();
    assert_eq!(
        await_job(Copy::new(vec![inner], Location::local(&target))),
        Outcome::Ok
    );
    assert_eq!(
        std::fs::read(target.join("message.txt")).unwrap(),
        b"A secret word"
    );
}

#[test]
fn search_looks_into_the_decoded_parts() {
    let (dir, cur) = maildir();
    std::fs::write(dir.path().join("mail.zip"), zip_of(MARKED, MESSAGE)).unwrap();
    let found = |text: &str, inside: bool| {
        let query = SearchQuery {
            roots: vec![Location::local(dir.path())],
            search_in_archives: inside,
            content: Some(ContentQuery::Text {
                needle: text.to_owned(),
                case_sensitive: true,
                whole_word: false,
                encoding: SearchEncoding::Auto,
            }),
            ..SearchQuery::default()
        };
        let mut hits = Vec::new();
        Searcher
            .search(&query, &CancelToken::default(), |event| {
                if let SearchEvent::Hit(hit) = event {
                    hits.push(hit.location);
                }
            })
            .unwrap();
        hits
    };
    let hits = found("Schöne Grüße", true);
    for container in [
        Location::local(cur.join(file_name(MARKED))),
        Location::local(cur.join(UNMARKED)),
    ] {
        assert!(hits.contains(&at(&container, "message.txt")), "{hits:?}");
    }
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert_eq!(found("Schöne Grüße", false), Vec::<Location>::new());
}

#[test]
fn limits_of_the_settings_apply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.eml");
    std::fs::write(&path, MESSAGE).unwrap();
    let vfs = ArchiveVfs::new(ArchivesConfig {
        max_entries: 3,
        ..ArchivesConfig::default()
    });
    assert!(names(&vfs, &Location::local(&path)).is_err());
    // Messages in messages.
    let vfs = ArchiveVfs::new(ArchivesConfig {
        max_nested_depth: 1,
        ..ArchivesConfig::default()
    });
    let inner = at(&Location::local(&path), "inner.eml");
    assert!(names(&vfs, &Location::local(&path)).is_ok());
    assert!(names(&vfs, &inner).is_err());
    // What is left out is said.
    let mut many = b"Subject: x\nContent-Type: multipart/mixed; boundary=b\n\n".to_vec();
    many.extend(b"--b\nContent-Type: image/png\n\nx\n".repeat(1002));
    std::fs::write(&path, many).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let listed = names(&vfs, &container).unwrap();
    assert_eq!(listed.len(), 1002);
    assert!(listed.contains(&"picture (1000).png".to_owned()));
    let note = String::from_utf8(read(&vfs, &at(&container, "omitted.txt"))).unwrap();
    assert!(
        note.starts_with("2 parts of this message are not shown"),
        "{note}"
    );
}

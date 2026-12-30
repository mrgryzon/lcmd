//! Messages saved by Outlook (`.msg`, `.oft`) through `ArchiveVfs`: which files count as
//! messages, inside other archives, attached to each other, damaged, and the jobs, the
//! search and the viewer that read them. The messages are made here.

#[path = "../../lcmd-formats/tests/support/outlook_builder.rs"]
mod outlook_builder;
#[path = "support/read_only_conformance.rs"]
mod support;

use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::search::{ContentQuery, SearchEncoding, SearchEvent, SearchQuery, Searcher};
use lcmd_core::vfs::archive::tool::ArchiveTool;
use lcmd_core::vfs::archive::{
    SevenZipFormat, is_archive_file, is_archive_name, is_outlook_name, needs_content_probe,
    probe_archive_file, probe_archive_reader,
};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::viewer::SpooledFile;
use lcmd_core::{
    ArchivesConfig, BasicPlatform, CancelToken, Copy, Location, ReadOnlyReason, TestArchive,
    Unpack, Vfs, VfsError,
};
use outlook_builder::{DATE, Mapi, NAMES, Node, PICTURE, compound, large, message};

const INNER: &str = "Re_ inner.msg";
const HEADERS: &str = "From: Ann <ann@example.org>\nTo: Bob <bob@example.org>\n\
                       Subject: Grüße\nDate: Tue, 14 Nov 2023 22:13:20 +0000\n";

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

/// Everything in [`message`], also in the message attached to it.
fn check_message(vfs: &dyn Vfs, container: &Location) {
    assert_eq!(names(vfs, container).unwrap(), NAMES);
    let read = |name: &str| read(vfs, &at(container, name));
    assert_eq!(read("headers.txt"), HEADERS.as_bytes());
    assert_eq!(read("message.txt"), "Zażółć".as_bytes());
    assert_eq!(read("message.html"), "<meta charset=utf-8>ü".as_bytes());
    assert_eq!(read("message (2).txt"), [0, 1, 255]);
    assert_eq!(read("żółw.png"), PICTURE);
    assert_eq!(read("large.bin"), large());
    let entry = vfs.stat(&at(container, "large.bin")).unwrap();
    assert_eq!(entry.size, Some(80_000));
    assert_eq!(entry.modified, Some(UNIX_EPOCH + Duration::from_secs(DATE)));
    let inner = at(container, INNER);
    assert_eq!(
        names(vfs, &inner).unwrap(),
        ["deep.bin", "headers.txt", "message.txt"]
    );
    assert_eq!(
        self::read(vfs, &at(&inner, "message.txt")),
        b"A secret word"
    );
    assert_eq!(self::read(vfs, &at(&inner, "deep.bin")), [7; 9000]);
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, contents) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(contents).unwrap();
    }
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
fn messages_open_wherever_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for (name, sector) in [("a.msg", 512), ("Template.OFT", 4096)] {
        let data = compound(&message().outer(), sector);
        let path = dir.path().join(name);
        std::fs::write(&path, &data).unwrap();
        check_message(&vfs, &Location::local(&path));
        let zip = dir.path().join("mail.zip");
        std::fs::write(&zip, zip_of(&[(name, &data)])).unwrap();
        let member = at(&Location::local(&zip), name);
        assert!(vfs.is_message(&member, &CancelToken::default()).unwrap());
        check_message(&vfs, &member);
    }
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.msg");
    let data = message().file();
    std::fs::write(&path, &data).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let (root, file) = (at(&container, ""), at(&container, "message.txt"));
    support::read_only_info_and_properties(&vfs, &root);
    support::read_only_file_io(&vfs, &file, "Zażółć".as_bytes());
    support::read_only_refuses_writes(&vfs, &file, &at(&container, "new.txt"));
    support::read_only_errors_and_cancellation(&vfs, &root, &file, &at(&container, "missing"));
    let info = vfs.info(&root);
    assert_eq!(info.kind.as_str(), "archive/message");
    assert_eq!(info.read_only, Some(ReadOnlyReason::Format));
    assert_eq!(std::fs::read(&path).unwrap(), data);
}

/// Files of other programs that are called `.msg`, too.
fn others() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("empty.msg", Vec::new()),
        ("text.msg", b"Subject: x\n\nA secret word".to_vec()),
        ("zip.msg", zip_of(&[("a.txt", b"A secret word")])),
        (
            "word.oft",
            compound(&[Node::Stream("WordDocument".into(), vec![1; 5000])], 512),
        ),
        ("cut.msg", message().file()[..600].to_vec()),
    ]
}

#[test]
fn only_messages_are_taken_for_messages() {
    let dir = tempfile::tempdir().unwrap();
    let is = |name: &str, contents: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        assert!(!is_archive_name(name) && needs_content_probe(name) && is_outlook_name(name));
        let found = is_archive_file(name, Some(&path));
        assert_eq!(probe_archive_file(name, Some(&path)).unwrap(), found);
        let mut reader = Cursor::new(contents);
        assert_eq!(
            probe_archive_reader(name, &mut reader, contents.len() as u64),
            found
        );
        let vfs = ArchiveVfs::default();
        let is_message = vfs.is_message(&Location::local(&path), &CancelToken::default());
        assert_eq!(is_message.unwrap(), found);
        found
    };
    let data = message().file();
    assert!(is("a.msg", &data) && is("B.MSG", &data) && is("c.oft", &data));
    for (name, contents) in others() {
        assert!(!is(name, &contents), "{name}");
    }
    assert!(!is_outlook_name("a.eml") && !is_outlook_name("a.txt"));
    assert!(probe_archive_file("d.msg", Some(&dir.path().join("d.msg"))).is_err());
}

#[test]
fn jobs_read_messages() {
    let dir = tempfile::tempdir().unwrap();
    let data = message().file();
    let archive = dir.path().join("a.msg");
    std::fs::write(&archive, &data).unwrap();
    assert_eq!(await_job(TestArchive::new(archive.clone())), Outcome::Ok);
    let target = dir.path().join("out");
    assert_eq!(await_job(Unpack::new(&archive, &target)), Outcome::Ok);
    assert_eq!(std::fs::read(target.join("large.bin")).unwrap(), large());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), NAMES.len());
    // An attached message is a file that opens by itself.
    let vfs = ArchiveVfs::default();
    let inner = Location::local(target.join(INNER));
    assert_eq!(read(&vfs, &at(&inner, "message.txt")), b"A secret word");
    // Copied out of a message in a message in a ZIP archive.
    let zip = dir.path().join("mail.zip");
    std::fs::write(&zip, zip_of(&[("m/a.msg", &data)])).unwrap();
    let inner = at(&at(&Location::local(&zip), "m/a.msg"), INNER);
    let copied = dir.path().join("copied");
    std::fs::create_dir(&copied).unwrap();
    assert_eq!(
        await_job(Copy::new(
            vec![at(&inner, "deep.bin")],
            Location::local(&copied)
        )),
        Outcome::Ok
    );
    assert_eq!(std::fs::read(copied.join("deep.bin")).unwrap(), [7; 9000]);
    assert_eq!(std::fs::read(&archive).unwrap(), data, "never changed");
}

/// The end of an attachment is not in the file: said, never a short file without a word.
#[test]
fn a_damaged_message_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("a.msg");
    let mut data = message().file();
    // In the allocation table, the first sectors of the large attachment follow each
    // other: the chain ends after the first.
    let table = u32::from_le_bytes(*data[76..].first_chunk().unwrap()) as usize;
    let table = (table + 1) * 512;
    assert_eq!(data[table..table + 4], [1, 0, 0, 0]);
    data[table..table + 4].copy_from_slice(&0xFFFF_FFFE_u32.to_le_bytes());
    std::fs::write(&archive, &data).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&archive);
    assert_eq!(names(&vfs, &container).unwrap(), NAMES);
    assert_eq!(read(&vfs, &at(&container, "żółw.png")), PICTURE);
    let mut found = Vec::new();
    let error = vfs
        .open_read(&at(&container, "large.bin"))
        .unwrap()
        .read_to_end(&mut found)
        .unwrap_err();
    assert!(error.to_string().contains("cut off"), "{error}");
    assert_eq!(found, large()[..511]);
    assert_ne!(await_job(TestArchive::new(archive.clone())), Outcome::Ok);
}

#[test]
fn search_looks_into_messages_and_past_other_files() {
    let dir = tempfile::tempdir().unwrap();
    let data = message().file();
    let mut files = others();
    files.push(("a.msg", data));
    for (name, contents) in &files {
        std::fs::write(dir.path().join(name), contents).unwrap();
    }
    let members: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, contents)| (*name, contents.as_slice()))
        .collect();
    let zip = dir.path().join("mail.zip");
    std::fs::write(&zip, zip_of(&members)).unwrap();
    let found = |inside: bool| {
        let query = SearchQuery {
            roots: vec![Location::local(dir.path())],
            search_in_archives: inside,
            content: Some(ContentQuery::Text {
                needle: "A secret word".to_owned(),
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
        hits
    };
    let hits = found(true);
    let (local, zip) = (
        Location::local(dir.path().join("a.msg")),
        Location::local(zip),
    );
    for message in [local, at(&zip, "a.msg")] {
        let text = at(&at(&message, INNER), "message.txt");
        assert!(hits.contains(&text), "{hits:?}");
    }
    let text = at(&zip, "text.msg");
    assert!(hits.contains(&text), "{hits:?}");
    // The text itself, too.
    assert_eq!(hits.len(), 4, "{hits:?}");
    assert_eq!(found(false).len(), 1);
}

#[test]
fn limits_of_the_settings_apply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.msg");
    std::fs::write(&path, message().file()).unwrap();
    let container = Location::local(&path);
    let vfs = ArchiveVfs::new(ArchivesConfig {
        max_entries: 3,
        ..ArchivesConfig::default()
    });
    assert!(names(&vfs, &container).is_err());
    let vfs = ArchiveVfs::new(ArchivesConfig {
        max_nested_depth: 1,
        ..ArchivesConfig::default()
    });
    assert!(names(&vfs, &container).is_ok());
    assert!(names(&vfs, &at(&container, INNER)).is_err());
}

#[test]
fn what_is_not_in_the_message_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.msg");
    let link = |name: &str| {
        Mapi::default()
            .integer(0x3705, 7)
            .text(0x3707, name)
            .text(0x370D, "https://example.org/x")
    };
    let mut message = Mapi::default().text(0x37, "x").attachment(link("a.docx"));
    for _ in 0..1001 {
        message = message.attachment(Mapi::default().text(0x3707, "p.png").binary(0x3701, b"x"));
    }
    std::fs::write(&path, message.file()).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let listed = names(&vfs, &container).unwrap();
    assert!(listed.contains(&"p (999).png".to_owned()), "{listed:?}");
    assert_eq!(
        String::from_utf8(read(&vfs, &at(&container, "omitted.txt"))).unwrap(),
        "2 parts of this message are not shown: the message has too many parts, or too many \
         inside each other.\n\
         “a.docx” is not in this message, which has only a link to it: https://example.org/x\n"
    );
}

#[test]
fn the_viewer_gets_the_header_and_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let shown = |data: &[u8], limit: u64| {
        let path = dir.path().join("a.msg");
        std::fs::write(&path, data).unwrap();
        let copy = SpooledFile::outlook_text(&path, limit, &CancelToken::default()).unwrap()?;
        let text = std::fs::read(copy.path()).unwrap();
        Some((
            String::from_utf8_lossy(&text).into_owned(),
            copy.truncated(),
        ))
    };
    let text = format!("{HEADERS}\nZażółć");
    let data = message().file();
    assert_eq!(shown(&data, 1000), Some((text, false)));
    assert_eq!(shown(&data, 5), Some(("From:".to_owned(), true)));
    // Only a web page.
    let page = Mapi::default().text(0x37, "x").binary(0x1013, b"<p>y");
    assert_eq!(
        shown(&page.file(), 1000),
        Some(("Subject: x\n\n<p>y".to_owned(), false))
    );
    for (name, contents) in others() {
        assert_eq!(shown(&contents, 1000), None, "{name}");
    }
    let path = dir.path().join("a.msg");
    let cancel = CancelToken::default();
    cancel.cancel();
    let error = SpooledFile::outlook_text(&path, 1000, &cancel).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
}

/// Another reader of compound files reads what is made for an attached message.
#[test]
fn seven_zip_reads_an_attached_message() {
    let Some(tool) = SevenZipFormat::default().tools().into_iter().next() else {
        eprintln!("skipped: 7-Zip is not installed");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.msg");
    std::fs::write(&path, message().file()).unwrap();
    let inner = dir.path().join("inner.msg");
    let vfs = ArchiveVfs::default();
    let data = read(&vfs, &at(&Location::local(&path), INNER));
    std::fs::write(&inner, data).unwrap();
    let out = dir.path().join("out");
    unpack_with(&tool, &inner, &out);
    let stream = |name: &str| std::fs::read(out.join(name)).unwrap();
    assert_eq!(
        stream("__attach_version1.0_#00000000/__substg1.0_37010102"),
        [7; 9000]
    );
    assert_eq!(stream("__nameid_version1.0/__substg1.0_00020102"), [7; 32]);
    let words: Vec<u8> = "A secret word"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(stream("__substg1.0_1000001F"), words);
    // The header of the properties is that of a file: 32 bytes, then 16 for each.
    assert_eq!(stream("__properties_version1.0").len(), 32 + 2 * 16);
}

fn unpack_with(tool: &ArchiveTool, archive: &Path, out: &Path) {
    let mut to = std::ffi::OsString::from("-o");
    to.push(out);
    let output = std::process::Command::new(&tool.path)
        .args(["x", "-y", "-tCompound"])
        .arg(to)
        .arg(archive)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

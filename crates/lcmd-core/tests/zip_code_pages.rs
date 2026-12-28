//! ZIP member names stored in a DOS code page (old archives made by DOS and
//! Windows tools, without the UTF-8 flag): decoded with the configured code
//! page (`archives.zip_name_encoding`) the same way for the listing, reading
//! (F3), copying (F5), Unpack and Test, while names stored as UTF-8 (flag
//! bit 11, an Info-ZIP Unicode Path field, or UTF-8 bytes without the flag)
//! stay as they are; and rewriting such an archive (Delete, Pack into it)
//! keeps the stored names of the members it does not touch. Synthetic
//! archives built byte by byte here.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::code_page::CodePage;
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::member_names::MemberNames;
use lcmd_core::{
    AddToArchive, Answer, ArchivesConfig, BasicPlatform, CancelToken, ConflictPolicy, Copy,
    DeleteFromZip, JobEvent, JobManager, JobState, Location, Operation, Outcome, TestArchive,
    Unpack, Vfs, VfsRegistry, ZipNameEncoding,
};

const UTF8_FLAG: u16 = 0x0800;

/// One member of a synthetic archive (stored, not compressed).
struct Entry {
    name: Vec<u8>,
    flags: u16,
    extra: Vec<u8>,
    data: Vec<u8>,
}

impl Entry {
    fn new(name: &[u8], data: &[u8]) -> Self {
        Self {
            name: name.to_vec(),
            flags: 0,
            extra: Vec::new(),
            data: data.to_vec(),
        }
    }

    fn utf8(name: &str, data: &[u8]) -> Self {
        Self {
            flags: UTF8_FLAG,
            ..Self::new(name.as_bytes(), data)
        }
    }

    fn dir(name: &[u8]) -> Self {
        Self::new(name, b"")
    }

    /// With an Info-ZIP Unicode Path field (0x7075, version 1) naming it
    /// `unicode`, for the stored name with CRC-32 `crc`.
    fn unicode_path(mut self, unicode: &str, crc: u32) -> Self {
        let mut field = vec![1];
        field.extend_from_slice(&crc.to_le_bytes());
        field.extend_from_slice(unicode.as_bytes());
        self.extra.extend_from_slice(&0x7075_u16.to_le_bytes());
        self.extra
            .extend_from_slice(&u16::try_from(field.len()).unwrap().to_le_bytes());
        self.extra.extend_from_slice(&field);
        self
    }
}

/// A ZIP archive "made by" MS-DOS (as PKZIP 2.04g writes one) of `entries`.
fn build(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        let offset = u32::try_from(out.len()).unwrap();
        let crc = crc32fast::hash(&entry.data);
        let size = u32::try_from(entry.data.len()).unwrap();
        let name_len = u16::try_from(entry.name.len()).unwrap();
        let extra_len = u16::try_from(entry.extra.len()).unwrap();
        let dir = entry.name.ends_with(b"/");
        // Local header.
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20_u16.to_le_bytes());
        out.extend_from_slice(&entry.flags.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // stored
        out.extend_from_slice(&0x6000_u16.to_le_bytes()); // 12:00
        out.extend_from_slice(&0x2C21_u16.to_le_bytes()); // 2002-01-01
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&extra_len.to_le_bytes());
        out.extend_from_slice(&entry.name);
        out.extend_from_slice(&entry.extra);
        out.extend_from_slice(&entry.data);
        // Central directory header: version made by 2.0 on MS-DOS (0).
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&entry.flags.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0x6000_u16.to_le_bytes());
        central.extend_from_slice(&0x2C21_u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&extra_len.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes()); // comment
        central.extend_from_slice(&0_u16.to_le_bytes()); // disk
        central.extend_from_slice(&0_u16.to_le_bytes()); // internal attributes
        let attributes: u32 = if dir { 0x10 } else { 0x20 };
        central.extend_from_slice(&attributes.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(&entry.name);
        central.extend_from_slice(&entry.extra);
    }
    let central_offset = u32::try_from(out.len()).unwrap();
    let count = u16::try_from(entries.len()).unwrap();
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&u32::try_from(central.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out
}

/// "Wiadomości" in CP852 ("ś" is 0x98).
const FOLDER_852: &[u8] = b"Wiadomo\x98ci/";
/// "Wiadomości/list ł.txt" in CP852 ("ł" is 0x88).
const FILE_852: &[u8] = b"Wiadomo\x98ci/list \x88.txt";
/// "Привет.txt" in CP866.
const FILE_866: &[u8] = b"\x8f\xe0\xa8\xa2\xa5\xe2.txt";

/// An archive mixing every way a name can be stored.
fn mixed() -> Vec<u8> {
    let stored_7075 = b"ZA\x8e\xa2.TXT";
    build(&[
        Entry::dir(FOLDER_852),
        Entry::new(FILE_852, b"letter"),
        Entry::new(b"\x88\xa2d\xab.txt", b"boat"),
        Entry::utf8("flagged ż.txt", b"flagged"),
        // UTF-8 without the flag (Info-ZIP on Linux): as it is, not CP852.
        Entry::new("unflagged ü.txt".as_bytes(), b"unflagged"),
        // A valid Unicode Path field: its name.
        Entry::new(stored_7075, b"unicode path")
            .unicode_path("zażółć.txt", crc32fast::hash(stored_7075)),
        // A Unicode Path field whose CRC does not match: ignored.
        Entry::new(b"bad\x88.txt", b"bad crc").unicode_path("wrong.txt", 0x1234_5678),
        Entry::new(b"plain.txt", b"plain"),
    ])
}

fn config(encoding: ZipNameEncoding) -> ArchivesConfig {
    ArchivesConfig {
        zip_name_encoding: encoding,
        ..ArchivesConfig::default()
    }
}

fn at(container: &Location, inner: impl AsRef<Path>) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.as_ref().to_path_buf()),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut names = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        names.extend(
            batch
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })
    .unwrap();
    names.sort();
    names
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn run<T: Operation + 'static>(encoding: ZipNameEncoding, operation: T) -> Outcome {
    let registry = VfsRegistry::with_archives_config(config(encoding));
    let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                let _ = reply.send(Answer::Skip);
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

/// Every file under `dir`, relative to it, with `/` between components.
fn files(dir: &Path) -> Vec<String> {
    let mut files: Vec<String> = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| {
            entry
                .path()
                .strip_prefix(dir)
                .unwrap()
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect();
    files.sort();
    files
}

/// The stored name bytes and flags of every member of the ZIP file `path`.
fn stored(path: &Path) -> Vec<(Vec<u8>, bool)> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|index| {
            let file = zip.by_index_raw(index).unwrap();
            (
                file.name_raw().to_vec(),
                file.flags().as_u16() & UTF8_FLAG != 0,
            )
        })
        .collect()
}

#[test]
fn names_are_decoded_with_the_configured_code_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("MRG.ZIP");
    fs::write(&path, mixed()).unwrap();
    let container = Location::local(&path);
    let vfs = ArchiveVfs::new(config(ZipNameEncoding::Cp852));
    assert_eq!(
        names(&vfs, &at(&container, "")),
        [
            "Wiadomości",
            "bad\u{142}.txt",
            "flagged ż.txt",
            "plain.txt",
            "unflagged ü.txt",
            "zażółć.txt",
            "łódź.txt",
        ]
    );
    assert_eq!(names(&vfs, &at(&container, "Wiadomości")), ["list ł.txt"]);
    // F3 reads the member under its decoded name.
    assert_eq!(
        read(&vfs, &at(&container, "Wiadomości/list ł.txt")),
        b"letter"
    );
    assert_eq!(read(&vfs, &at(&container, "zażółć.txt")), b"unicode path");
    assert_eq!(read(&vfs, &at(&container, "bad\u{142}.txt")), b"bad crc");
    // Properties tell the bytes as stored; UTF-8 names have no stored name.
    let stored_name = |inner: &str| {
        vfs.stat(&at(&container, inner))
            .unwrap()
            .property(lcmd_core::vfs::archive::keys::STORED_NAME)
            .and_then(|value| value.as_text().map(str::to_owned))
    };
    assert_eq!(
        stored_name("Wiadomości/list ł.txt").as_deref(),
        Some("Wiadomo\\x98ci/list \\x88.txt")
    );
    assert_eq!(stored_name("flagged ż.txt"), None);
    assert_eq!(stored_name("plain.txt"), None);
    // Decoded names are not reported as changed to be safe.
    let report = vfs
        .name_report(&container, &CancelToken::default())
        .unwrap();
    assert!(report.is_empty(), "{report:?}");

    // CP437 (the ZIP default) reads the same bytes as other letters.
    let vfs = ArchiveVfs::new(config(ZipNameEncoding::Cp437));
    let listed = names(&vfs, &at(&container, ""));
    assert!(listed.contains(&"Wiadomo\u{FF}ci".to_owned()), "{listed:?}");
    assert!(
        listed.contains(&"\u{EA}\u{F3}d\u{BD}.txt".to_owned()),
        "{listed:?}"
    );
    assert!(listed.contains(&"zażółć.txt".to_owned()), "{listed:?}");
    assert!(listed.contains(&"unflagged ü.txt".to_owned()), "{listed:?}");
    assert!(listed.iter().all(|name| !name.contains('\u{FFFD}')));
}

#[test]
fn cyrillic_names_decode_with_866() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ru.zip");
    fs::write(&path, build(&[Entry::new(FILE_866, b"privet")])).unwrap();
    let container = Location::local(&path);
    let vfs = ArchiveVfs::new(config(ZipNameEncoding::Cp866));
    assert_eq!(names(&vfs, &at(&container, "")), ["Привет.txt"]);
    assert_eq!(read(&vfs, &at(&container, "Привет.txt")), b"privet");
}

#[test]
fn unpack_test_and_copy_use_the_names_the_listing_shows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("MRG.ZIP");
    fs::write(&path, mixed()).unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let outcome = run(
        ZipNameEncoding::Cp852,
        Unpack::new(&path, &dest).with_conflict_policy(ConflictPolicy::Overwrite),
    );
    assert!(outcome.is_success(), "{outcome:?}");
    assert_eq!(
        files(&dest),
        [
            "Wiadomości/list ł.txt",
            "bad\u{142}.txt",
            "flagged ż.txt",
            "plain.txt",
            "unflagged ü.txt",
            "zażółć.txt",
            "łódź.txt",
        ]
    );
    assert_eq!(
        fs::read(dest.join("Wiadomości").join("list ł.txt")).unwrap(),
        b"letter"
    );

    // Unpacking one selected member by its decoded name.
    let selected = dir.path().join("selected");
    fs::create_dir(&selected).unwrap();
    let outcome = run(
        ZipNameEncoding::Cp852,
        Unpack::new(&path, &selected)
            .selected(vec![PathBuf::from("Wiadomości")])
            .with_conflict_policy(ConflictPolicy::Overwrite),
    );
    assert!(outcome.is_success(), "{outcome:?}");
    assert_eq!(files(&selected), ["Wiadomości/list ł.txt"]);

    assert_eq!(
        run(ZipNameEncoding::Cp852, TestArchive::new(&path)),
        Outcome::Ok
    );

    // F5 out of the archive.
    let copied = dir.path().join("copied");
    fs::create_dir(&copied).unwrap();
    let container = Location::local(&path);
    let outcome = run(
        ZipNameEncoding::Cp852,
        Copy::new(
            vec![at(&container, "Wiadomości/list ł.txt")],
            Location::local(&copied),
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(copied.join("list ł.txt")).unwrap(), b"letter");
}

#[test]
fn rewriting_keeps_the_stored_names_of_untouched_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("MRG.ZIP");
    fs::write(&path, mixed()).unwrap();
    let before = stored(&path);

    // Delete one member by the name it is shown with.
    let outcome = run(
        ZipNameEncoding::Cp852,
        DeleteFromZip::new(&path, vec![PathBuf::from("łódź.txt")]),
    );
    assert_eq!(outcome, Outcome::Ok);
    let after = stored(&path);
    let expected: Vec<(Vec<u8>, bool)> = before
        .iter()
        .filter(|(name, _)| name.as_slice() != b"\x88\xa2d\xab.txt")
        .cloned()
        .collect();
    assert_eq!(after, expected);
    // The member named by its Unicode Path field is read back under that
    // name (as UTF-8 with the flag, which is how the zip crate reports it).
    assert!(after.contains(&("zażółć.txt".as_bytes().to_vec(), true)));
    assert!(after.contains(&(FILE_852.to_vec(), false)));
    let vfs = ArchiveVfs::new(config(ZipNameEncoding::Cp852));
    let container = Location::local(&path);
    assert_eq!(
        read(&vfs, &at(&container, "Wiadomości/list ł.txt")),
        b"letter"
    );

    // Pack a new file into it: it is stored as UTF-8 with the flag, the
    // others as they were.
    let source = dir.path().join("nowy ż.txt");
    fs::write(&source, b"new").unwrap();
    let outcome = run(
        ZipNameEncoding::Cp852,
        AddToArchive::new(&path, vec![Location::local(&source)], PathBuf::new()),
    );
    assert_eq!(outcome, Outcome::Ok);
    let mut expected = after;
    expected.push(("nowy ż.txt".as_bytes().to_vec(), true));
    assert_eq!(stored(&path), expected);
    let vfs = ArchiveVfs::new(config(ZipNameEncoding::Cp852));
    assert_eq!(read(&vfs, &at(&container, "nowy ż.txt")), b"new");
    assert_eq!(
        read(&vfs, &at(&container, "Wiadomości/list ł.txt")),
        b"letter"
    );

    // A file named like the decoded member is a conflict with it (`run`
    // answers Skip); when it replaces it, its name is stored as UTF-8.
    let source = dir.path().join("list ł.txt");
    fs::write(&source, b"reply").unwrap();
    let add = AddToArchive::new(
        &path,
        vec![Location::local(&source)],
        PathBuf::from("Wiadomości"),
    );
    assert_eq!(
        run(ZipNameEncoding::Cp852, add.clone()),
        Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![Location::local(&source)],
            links: lcmd_core::LeftOutLinks::default(),
        }
    );
    assert_eq!(stored(&path), expected);
    let outcome = run(
        ZipNameEncoding::Cp852,
        add.with_conflict_policy(ConflictPolicy::Overwrite),
    );
    assert_eq!(outcome, Outcome::Ok);
    expected.retain(|(name, _)| name != FILE_852);
    expected.push(("Wiadomości/list ł.txt".as_bytes().to_vec(), true));
    assert_eq!(stored(&path), expected);

    // Deleting the decoded folder takes the member inside it too.
    let outcome = run(
        ZipNameEncoding::Cp852,
        DeleteFromZip::new(&path, vec![PathBuf::from("Wiadomości")]),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert!(
        stored(&path)
            .iter()
            .all(|(name, _)| !name.starts_with(b"Wiadomo"))
    );
}

#[test]
fn windows_rules_apply_to_decoded_names() {
    // Decoded letters are kept; characters Windows refuses still map.
    let decoded = CodePage::Cp852.decode(b"a\x88:b?.txt").unwrap();
    assert_eq!(decoded, "ał:b?.txt");
    let mut names = MemberNames::new(true);
    let placement = names.place_tracked(decoded.as_bytes(), false).unwrap();
    assert_eq!(placement.path, PathBuf::from("ał\u{FF1A}b\u{FF1F}.txt"));
    let mut names = MemberNames::new(true);
    let placement = names
        .place_tracked(CodePage::Cp852.decode(FILE_852).unwrap().as_bytes(), false)
        .unwrap();
    assert_eq!(placement.path, Path::new("Wiadomości").join("list ł.txt"));
    assert!(!placement.changed);
}

#[test]
fn automatic_follows_the_interface_language() {
    // The only test of this binary that sets the language.
    lcmd_core::i18n::set_language("pl_PL.UTF-8");
    assert_eq!(
        config(ZipNameEncoding::Auto).zip_code_page(),
        CodePage::Cp852
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("MRG.ZIP");
    fs::write(&path, mixed()).unwrap();
    let container = Location::local(&path);
    let vfs = ArchiveVfs::new(config(ZipNameEncoding::Auto));
    assert!(names(&vfs, &at(&container, "")).contains(&"łódź.txt".to_owned()));
    // A fixed code page wins over the language.
    let vfs = ArchiveVfs::new(config(ZipNameEncoding::Cp866));
    assert!(!names(&vfs, &at(&container, "")).contains(&"łódź.txt".to_owned()));
}

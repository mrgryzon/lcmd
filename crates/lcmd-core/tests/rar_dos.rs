//! RAR archives made by the DOS RAR 2.01 of 22 February 1997 (the format of RAR 1.5 to 2.x:
//! upper-case 8.3 names in an OEM code page, `.r00` volumes, the DOS self-extracting module
//! built into `RAR.EXE`). The `tests/fixtures/rar/dos-*` files hold synthetic content made
//! under `DOSBox`; `tests/fixtures/rar/README.md` says how and what each file is.
//!
//! These tests need `7z` and `unrar` on PATH (the test container has both).
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::code_page::CodePage;
use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::archive::{is_archive_file, update_refusal, volumes};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry, rar};
use lcmd_core::{
    ArchivesConfig, BasicPlatform, CancelToken, Location, Password, PasswordError, TestArchive,
    Unpack, Vfs, VfsError, ZipNameEncoding,
};

const README: &str = "lcmd task 391 synthetic readme\r\nsecond line\r\n";
const GUIDE: &str = "guide text\r\n";
const DEEP: &[u8] = b"deep file\r\n";
/// The first bytes of `DATA.BIN` (3000 pseudo-random bytes made with Python's `random`,
/// seed 391).
const DATA_START: [u8; 8] = [0xfc, 0x56, 0x7b, 0x4b, 0x53, 0xf8, 0x12, 0xfd];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../lcmd-formats/tests/fixtures/rar")
        .join(name)
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap()
}

fn at(container: &Path, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(container)),
        inner: ArchivePath(inner.into()),
    }
}

/// Name, size and directory flag of every entry at `inner`, sorted by name.
fn list(
    vfs: &ArchiveVfs,
    archive: &Path,
    inner: &str,
) -> Result<Vec<(String, Option<u64>, bool)>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(&at(archive, inner), &CancelToken::default(), &mut |chunk| {
        all.extend(
            chunk
                .into_iter()
                .map(|e| (e.name.to_string_lossy().into_owned(), e.size, e.is_dir())),
        );
    })?;
    all.sort();
    Ok(all)
}

fn read_all(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut reader = vfs.open_read(location).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// A directory with links to only the named tools, and a browser using just those.
fn with_tools(tools: &[&str]) -> Option<(tempfile::TempDir, ArchiveVfs)> {
    with_tools_and(tools, ZipNameEncoding::Cp437)
}

/// [`with_tools`], decoding names in a DOS code page with `encoding`.
fn with_tools_and(
    tools: &[&str],
    encoding: ZipNameEncoding,
) -> Option<(tempfile::TempDir, ArchiveVfs)> {
    let dir = scratch();
    for tool in tools {
        let real = rar::detect_tools(None)
            .into_iter()
            .find(|t| t.path.file_name().is_some_and(|n| n == *tool))?;
        std::os::unix::fs::symlink(real.path, dir.path().join(tool)).unwrap();
    }
    let vfs = ArchiveVfs::new(config(encoding)).with_rar_search_path(dir.path());
    Some((dir, vfs))
}

fn config(encoding: ZipNameEncoding) -> ArchivesConfig {
    ArchivesConfig {
        zip_name_encoding: encoding,
        ..ArchivesConfig::default()
    }
}

fn await_job(operation: impl Operation + 'static) -> Outcome {
    await_job_with(ZipNameEncoding::Cp437, operation)
}

/// [`await_job`] with names in a DOS code page decoded with `encoding`.
fn await_job_with(encoding: ZipNameEncoding, operation: impl Operation + 'static) -> Outcome {
    let registry = VfsRegistry::with_archives_config(config(encoding));
    let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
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

/// The tree every DOS fixture (but the two with high-byte names) holds.
fn check_browse(vfs: &ArchiveVfs, archive: &Path, what: &str) {
    assert_eq!(
        list(vfs, archive, "").unwrap(),
        [
            ("DATA.BIN".to_owned(), Some(3000), false),
            ("DOCS".to_owned(), Some(0), true),
            (
                "README.TXT".to_owned(),
                Some(README.len() as u64 * 3),
                false
            ),
        ],
        "{what}"
    );
    assert_eq!(
        list(vfs, archive, "DOCS").unwrap(),
        [
            ("GUIDE.TXT".to_owned(), Some(GUIDE.len() as u64 * 40), false),
            ("SUB".to_owned(), Some(0), true),
        ],
        "{what}"
    );
    assert_eq!(
        list(vfs, archive, "DOCS/SUB").unwrap(),
        [("DEEP.TXT".to_owned(), Some(DEEP.len() as u64), false)],
        "{what}"
    );
    assert_eq!(
        read(vfs, archive, "DOCS/SUB/DEEP.TXT", what),
        DEEP,
        "{what}"
    );
    assert_eq!(
        read(vfs, archive, "DOCS/GUIDE.TXT", what),
        GUIDE.repeat(40).as_bytes(),
        "{what}"
    );
    assert_eq!(
        read(vfs, archive, "README.TXT", what),
        README.repeat(3).as_bytes(),
        "{what}"
    );
    let data = read(vfs, archive, "DATA.BIN", what);
    assert_eq!(data.len(), 3000, "{what}");
    assert_eq!(data[..8], DATA_START, "{what}");
}

fn read(vfs: &ArchiveVfs, archive: &Path, inner: &str, what: &str) -> Vec<u8> {
    read_all(vfs, &at(archive, inner)).unwrap_or_else(|error| panic!("{what}: {inner}: {error}"))
}

/// Unpacks `archive` (any volume of its set) and tests it.
fn check_unpack_and_test(archive: &Path, dir: &Path) {
    let name = archive.file_name().unwrap().to_string_lossy();
    let target = dir.join(format!("unpacked-{name}"));
    assert_eq!(
        await_job(Unpack::new(archive, &target)),
        Outcome::Ok,
        "unpack {name}"
    );
    assert_eq!(
        fs::read(target.join("DOCS/SUB/DEEP.TXT")).unwrap(),
        DEEP,
        "{name}"
    );
    assert_eq!(fs::read(target.join("DATA.BIN")).unwrap().len(), 3000);
    assert_eq!(
        await_job(TestArchive::new(archive)),
        Outcome::Ok,
        "test {name}"
    );
}

fn copy_all(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .map(|name| {
            let path = dir.join(name);
            fs::copy(fixture(name), &path).unwrap();
            path
        })
        .collect()
}

#[test]
fn dos_archives_list_and_read_with_either_tool() {
    for tools in [&["7z", "unrar"][..], &["7z"], &["unrar"]] {
        let Some((_dir, vfs)) = with_tools(tools) else {
            return;
        };
        // A plain archive (folders, stored and packed members), a solid one, the first
        // volume of a set and a self-extracting archive (found by its content: the name
        // says "program").
        for name in [
            "dos-plain.rar",
            "dos-solid.rar",
            "dos-vol.rar",
            "dos-sfx.exe",
        ] {
            if name == "dos-vol.rar" && tools == ["7z"] {
                // 7-Zip fails the CRC check of a member that continues into the next
                // volume of an old (RAR 2.x) set; lcmd then lists with unrar (next test).
                continue;
            }
            check_browse(&vfs, &fixture(name), &format!("{name} with {tools:?}"));
        }
    }
}

#[test]
fn old_volume_sets_are_read_with_unrar_even_when_7zip_is_preferred() {
    let Some((_dir, _vfs)) = with_tools(&["7z", "unrar"]) else {
        return;
    };
    let tools = rar::detect_tools(None);
    for name in ["dos-vol.rar", "dos-vsfx.exe"] {
        let listing = rar::list_archive(
            &fixture(name),
            &tools,
            CodePage::Cp437,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(listing.tool.kind, rar::ToolKind::Unrar, "{name}");
        assert!(!listing.needs_unrar, "{name}");
        assert_eq!(listing.entries.len(), 6, "{name}");
    }
    // A plain archive of the same RAR version stays with 7-Zip.
    let listing = rar::list_archive(
        &fixture("dos-plain.rar"),
        &tools,
        CodePage::Cp437,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(listing.tool.kind, rar::ToolKind::SevenZip);
}

#[test]
fn old_volume_sets_without_unrar_say_that_they_need_it() {
    let Some((_dir, vfs)) = with_tools(&["7z"]) else {
        return;
    };
    let seven_zip: Vec<_> = rar::detect_tools(None)
        .into_iter()
        .filter(|tool| tool.kind == rar::ToolKind::SevenZip)
        .collect();
    for name in ["dos-vol.rar", "dos-vsfx.exe"] {
        let listing = rar::list_archive(
            &fixture(name),
            &seven_zip,
            CodePage::Cp437,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(listing.tool.kind, rar::ToolKind::SevenZip, "{name}");
        assert!(listing.needs_unrar, "{name}");
        // A member in one volume reads; the one continued into the next volume fails
        // with a message that says what to install, not 7-Zip's CRC error.
        assert_eq!(read(&vfs, &fixture(name), "DOCS/SUB/DEEP.TXT", name), DEEP);
        let error = read_all(&vfs, &at(&fixture(name), "DATA.BIN")).unwrap_err();
        assert!(error.contains(rar::OLD_VOLUMES_MESSAGE), "{name}: {error}");
    }
    // A plain archive of the same RAR version needs nothing more.
    let listing = rar::list_archive(
        &fixture("dos-plain.rar"),
        &seven_zip,
        CodePage::Cp437,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(!listing.needs_unrar);
}

/// Whether the tools on `PATH` can unpack a packed RAR member: `unrar`, or a 7-Zip with RAR
/// decoders (Debian's `7zip` has none), found the way the code finds out.
fn rar_decoder_available() -> bool {
    rar::detect_tools(None)
        .iter()
        .any(|tool| tool.kind == rar::ToolKind::Unrar || rar::seven_zip_decodes_rar(tool))
}

/// An error that names unrar: the packed members need a RAR decoder, or (a volume set of
/// RAR 2.x, where 7-Zip fails on a member that continues into the next volume) unrar itself.
fn says_what_to_install(message: &str) -> bool {
    message.contains(rar::NO_DECODER_MESSAGE) || message.contains(rar::OLD_VOLUMES_MESSAGE)
}

/// What the tests that read packed members of `archive` check where no tool can unpack them:
/// the error says what to install, for browsing, unpacking and testing.
fn check_no_decoder_error(archive: &Path, dir: &Path) {
    let vfs = ArchiveVfs::default();
    // Stored members (random data, short files) read; the packed ones fail with the message.
    let mut failed = 0;
    for inner in [
        "DATA.BIN",
        "DOCS/GUIDE.TXT",
        "DOCS/SUB/DEEP.TXT",
        "README.TXT",
    ] {
        if let Err(error) = read_all(&vfs, &at(archive, inner)) {
            assert!(says_what_to_install(&error), "{inner}: {error}");
            failed += 1;
        }
    }
    assert!(failed > 0, "no member needs a RAR decoder");
    for outcome in [
        await_job(Unpack::new(archive, dir.join("unpacked"))),
        await_job(TestArchive::new(archive)),
    ] {
        let messages: Vec<String> = match outcome {
            Outcome::Failed(error) => vec![error.to_string()],
            Outcome::Partial { errors, .. } => errors
                .iter()
                .map(|error| error.message.to_string())
                .collect(),
            other => panic!("{other:?}"),
        };
        assert!(
            messages.iter().any(|message| says_what_to_install(message)),
            "{messages:?}"
        );
    }
}

#[test]
fn dos_self_extracting_archives_are_recognised_by_content() {
    if with_tools(&["7z"]).is_none() {
        return;
    }
    let dir = scratch();
    let parts = copy_all(dir.path(), &["dos-sfx.exe"]);
    if !rar_decoder_available() {
        // Only a 7-Zip without RAR decoders (Debian's `7zip`): it lists the archive but
        // cannot unpack its packed members.
        check_no_decoder_error(&parts[0], dir.path());
        return;
    }
    // By name a program, not an archive (Enter runs it) ...
    assert!(!is_archive_file("dos-sfx.exe", Some(&parts[0])));
    // ... but opened as an archive (Ctrl+PgDn) it is one, a RAR one, read-only.
    let vfs = ArchiveVfs::default();
    check_browse(&vfs, &parts[0], "dos-sfx.exe");
    assert_eq!(vfs.info(&at(&parts[0], "")).kind.as_str(), "archive/rar");
    check_unpack_and_test(&parts[0], dir.path());
    assert_eq!(
        update_refusal(&parts[0]),
        Some(lcmd_core::vfs::archive::SFX_READ_ONLY_MESSAGE)
    );
}

#[test]
fn dos_volume_sets_open_from_any_volume() {
    if with_tools(&["7z"]).is_none() {
        return;
    }
    let dir = scratch();
    if !rar_decoder_available() {
        let parts = copy_all(
            dir.path(),
            &["dos-vol.rar", "dos-vol.r00", "dos-vol.r01", "dos-vol.r02"],
        );
        check_no_decoder_error(&parts[0], dir.path());
        return;
    }
    // The old naming: `name.rar` is the first volume, then `.r00`, `.r01`, …; the second
    // set starts with a self-extracting program (`name.exe`) instead.
    for names in [
        &["dos-vol.rar", "dos-vol.r00", "dos-vol.r01", "dos-vol.r02"][..],
        &[
            "dos-vsfx.exe",
            "dos-vsfx.r00",
            "dos-vsfx.r01",
            "dos-vsfx.r02",
            "dos-vsfx.r03",
        ],
    ] {
        let parts = copy_all(dir.path(), names);
        let vfs = ArchiveVfs::default();
        check_browse(&vfs, &parts[0], names[0]);
        for part in &parts[1..] {
            let name = part.file_name().unwrap().to_string_lossy();
            assert!(is_archive_file(&name, Some(part)), "{name}");
            assert_eq!(volumes::main_volume(part), Some(parts[0].clone()), "{name}");
            // A later volume is not opened as an archive of its own: the error names the
            // volume to open.
            match list(&vfs, part, "") {
                Err(VfsError::InvalidArchive { reason, .. }) => {
                    assert!(reason.contains(names[0]), "{reason}");
                }
                other => panic!("{name}: {other:?}"),
            }
        }
        assert_eq!(
            vfs.info(&at(&parts[0], "")).kind.as_str(),
            "archive/rar",
            "{}",
            names[0]
        );
        check_unpack_and_test(&parts[parts.len() - 1], dir.path());
        check_unpack_and_test(&parts[1], dir.path());
        assert_eq!(
            update_refusal(&parts[0]),
            Some(lcmd_core::vfs::archive::VOLUMES_READ_ONLY_MESSAGE)
        );
    }
    // A missing middle volume is named.
    fs::remove_file(dir.path().join("dos-vol.r00")).unwrap();
    match list(&ArchiveVfs::default(), &dir.path().join("dos-vol.rar"), "") {
        Err(VfsError::InvalidArchive { reason, .. }) => {
            assert!(reason.contains("dos-vol.r00"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn dos_encrypted_archives_need_the_password_and_wrong_ones_are_reported() {
    let Some((_dir, vfs)) = with_tools(&["7z", "unrar"]) else {
        return;
    };
    // RAR 2.x encrypts the data only: the names and sizes list without a password.
    let archive = fixture("dos-enc.rar");
    let container = Location::local(&archive);
    assert_eq!(list(&vfs, &archive, "").unwrap().len(), 3);
    let secret = at(&archive, "DOCS/SUB/DEEP.TXT");
    assert_eq!(vfs.needs_password(&secret), Some(container.clone()));
    let problem = |vfs: &ArchiveVfs| {
        let error = match vfs.open_read(&secret) {
            Ok(mut reader) => {
                let mut out = Vec::new();
                VfsError::from_io(&secret, reader.read_to_end(&mut out).unwrap_err())
            }
            Err(error) => error,
        };
        error.password().cloned()
    };
    assert_eq!(problem(&vfs), Some(PasswordError::required(&container)));
    vfs.remember_password(&container, Password::new("wrong-dos"));
    assert_eq!(problem(&vfs), Some(PasswordError::wrong(&container)));
    vfs.remember_password(&container, Password::new("SECRET"));
    assert_eq!(read_all(&vfs, &secret).unwrap(), DEEP);
    check_browse(&vfs, &archive, "dos-enc.rar with the password");
    // unrar cannot be given a password safely: it is refused with a reason.
    let Some((_only, unrar)) = with_tools(&["unrar"]) else {
        return;
    };
    unrar.remember_password(&container, Password::new("SECRET"));
    let message = read_all(&unrar, &secret).unwrap_err();
    assert!(message.contains("7-Zip"), "{message}");
}

// ----------------------------------------------------------------------------- DOS code pages

/// The tree of `dos-cp437.rar` read as code page 437: `D<0x88>R` is `DêR`, `<0x87><0x81>` is
/// `çü` and `A<0x88>B` is `AêB`.
fn check_cp437(vfs: &ArchiveVfs, what: &str) {
    let archive = fixture("dos-cp437.rar");
    assert_eq!(
        list(vfs, &archive, "").unwrap(),
        [
            ("AêB.TXT".to_owned(), Some(5), false),
            ("DêR".to_owned(), Some(0), true),
            ("PLAIN.TXT".to_owned(), Some(7), false),
        ],
        "{what}"
    );
    assert_eq!(
        list(vfs, &archive, "DêR").unwrap(),
        [("çü.TXT".to_owned(), Some(5), false)],
        "{what}"
    );
    assert_eq!(read(vfs, &archive, "DêR/çü.TXT", what), b"two\r\n");
    assert_eq!(read(vfs, &archive, "AêB.TXT", what), b"one\r\n");
    assert_eq!(read(vfs, &archive, "PLAIN.TXT", what), b"plain\r\n");
    // The stored bytes are the member's "Name in archive"; no name is reported as changed.
    let stored_name = |inner: &str| {
        vfs.stat(&at(&archive, inner))
            .unwrap()
            .property(lcmd_core::vfs::archive::keys::STORED_NAME)
            .and_then(|value| value.as_text().map(str::to_owned))
    };
    assert_eq!(
        stored_name("DêR/çü.TXT").as_deref(),
        Some("D\\x88R/\\x87\\x81.TXT"),
        "{what}"
    );
    assert_eq!(stored_name("DêR").as_deref(), Some("D\\x88R"), "{what}");
    assert_eq!(stored_name("PLAIN.TXT"), None, "{what}");
    let report = vfs
        .name_report(&Location::local(&archive), &CancelToken::default())
        .unwrap();
    assert!(report.is_empty(), "{what}: {report:?}");
}

#[test]
fn dos_code_page_names_are_decoded_with_the_setting() {
    for tools in [&["7z", "unrar"][..], &["7z"]] {
        let Some((_dir, vfs)) = with_tools_and(tools, ZipNameEncoding::Cp437) else {
            return;
        };
        check_cp437(&vfs, &format!("{tools:?}"));
        let Some((_dir, vfs)) = with_tools_and(tools, ZipNameEncoding::Cp852) else {
            return;
        };
        let archive = fixture("dos-cp852.rar");
        assert_eq!(
            list(&vfs, &archive, "").unwrap(),
            [
                ("CZč.TXT".to_owned(), Some(5), false),
                ("łó.TXT".to_owned(), Some(4), false),
            ],
            "{tools:?}"
        );
        assert_eq!(read(&vfs, &archive, "CZč.TXT", "cp852"), b"cs2\r\n");
        assert_eq!(read(&vfs, &archive, "łó.TXT", "cp852"), b"cs\r\n");
        // The same bytes in another code page: other names, the same members.
        let Some((_dir, vfs)) = with_tools_and(tools, ZipNameEncoding::Cp437) else {
            return;
        };
        assert_eq!(
            list(&vfs, &archive, "").unwrap(),
            [
                ("CZƒ.TXT".to_owned(), Some(5), false),
                ("êó.TXT".to_owned(), Some(4), false),
            ],
            "{tools:?}"
        );
        assert_eq!(read(&vfs, &archive, "êó.TXT", "cp437"), b"cs\r\n");
    }
}

#[test]
fn dos_code_page_names_are_refused_with_unrar_alone() {
    // `unrar` for Unix cuts such names at their first byte above 0x7F (`D<0x88>R` becomes `D`):
    // the archive is refused with a reason instead of listed under wrong names.
    let Some((_dir, vfs)) = with_tools(&["unrar"]) else {
        return;
    };
    for name in ["dos-cp437.rar", "dos-cp852.rar"] {
        match list(&vfs, &fixture(name), "") {
            Err(VfsError::InvalidArchive { reason, .. }) => {
                assert!(reason.contains("DOS code page"), "{name}: {reason}");
                assert!(reason.contains("7-Zip"), "{name}: {reason}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    // The other DOS archives keep working with unrar.
    check_browse(&vfs, &fixture("dos-plain.rar"), "dos-plain.rar with unrar");
    let unrar: Vec<_> = rar::detect_tools(None)
        .into_iter()
        .filter(|tool| tool.kind == rar::ToolKind::Unrar)
        .collect();
    if unrar.is_empty() {
        return;
    }
    match rar::list_archive(
        &fixture("dos-cp437.rar"),
        &unrar,
        CodePage::Cp437,
        &CancelToken::default(),
    ) {
        Err(rar::RarError::Message(message)) => {
            assert_eq!(message, rar::UNRAR_DOS_NAMES_MESSAGE);
        }
        other => panic!("{other:?}"),
    }
    // With 7-Zip too, 7-Zip lists it.
    let tools = rar::detect_tools(None);
    let listing = rar::list_archive(
        &fixture("dos-cp437.rar"),
        &tools,
        CodePage::Cp437,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(listing.tool.kind, rar::ToolKind::SevenZip);
    let raw: Vec<_> = listing
        .entries
        .iter()
        .map(|entry| entry.raw_name.as_deref())
        .collect();
    assert_eq!(
        raw,
        [
            Some(&b"D\x88R"[..]),
            Some(&b"D\x88R/\x87\x81.TXT"[..]),
            Some(&b"A\x88B.TXT"[..]),
            None
        ]
    );
}

/// Every file and folder under `dir`, relative to it, with `/` between components; `None`
/// for a name that is not UTF-8.
fn tree(dir: &Path) -> Vec<Option<String>> {
    let mut all: Vec<_> = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let relative = entry.path().strip_prefix(dir).unwrap().to_str()?;
            Some(if entry.file_type().is_dir() {
                format!("{relative}/")
            } else {
                relative.to_owned()
            })
        })
        .collect();
    all.sort();
    all
}

#[test]
fn dos_code_page_names_unpack_under_the_decoded_names_and_test() {
    if with_tools(&["7z"]).is_none() {
        return;
    }
    let dir = scratch();
    let cp437 = fixture("dos-cp437.rar");
    let target = dir.path().join("cp437");
    assert_eq!(
        await_job_with(ZipNameEncoding::Cp437, Unpack::new(&cp437, &target)),
        Outcome::Ok
    );
    assert_eq!(
        tree(&target),
        ["AêB.TXT", "DêR/", "DêR/çü.TXT", "PLAIN.TXT"].map(|name| Some(name.to_owned()))
    );
    assert_eq!(fs::read(target.join("DêR/çü.TXT")).unwrap(), b"two\r\n");
    assert_eq!(fs::read(target.join("AêB.TXT")).unwrap(), b"one\r\n");
    // A selected folder, by the name the browser shows.
    let selected = dir.path().join("selected");
    let mut unpack = Unpack::new(&cp437, &selected);
    unpack.selected = Some(vec![PathBuf::from("DêR")]);
    assert_eq!(await_job_with(ZipNameEncoding::Cp437, unpack), Outcome::Ok);
    assert_eq!(
        tree(&selected),
        ["DêR/", "DêR/çü.TXT"].map(|name| Some(name.to_owned()))
    );
    let cp852 = fixture("dos-cp852.rar");
    let target = dir.path().join("cp852");
    assert_eq!(
        await_job_with(ZipNameEncoding::Cp852, Unpack::new(&cp852, &target)),
        Outcome::Ok
    );
    assert_eq!(
        tree(&target),
        ["CZč.TXT", "łó.TXT"].map(|name| Some(name.to_owned()))
    );
    assert_eq!(fs::read(target.join("łó.TXT")).unwrap(), b"cs\r\n");
    for (encoding, archive) in [
        (ZipNameEncoding::Cp437, &cp437),
        (ZipNameEncoding::Cp852, &cp852),
    ] {
        assert_eq!(
            await_job_with(encoding, TestArchive::new(archive)),
            Outcome::Ok,
            "{}",
            archive.display()
        );
    }
}

/// Creates an executable script standing in for 7-Zip (a child shell writes it, so that no
/// handle of this process keeps it open for writing while it runs).
fn fake_tool(path: &Path, script: &str) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
}

/// A browser whose `7z` prints `records` (`printf` text: `\210` is the byte 0x88) after the
/// header of a RAR listing, and writes the `-i!` argument it gets to `selected`.
fn fake_seven_zip(records: &str, encoding: ZipNameEncoding) -> (tempfile::TempDir, ArchiveVfs) {
    let dir = scratch();
    let selected = dir.path().join("selected");
    fake_tool(
        &dir.path().join("7z"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n l) printf -- 'Path = a.rar\\nType = Rar\\n\\n----------\\n{records}';;\n e) for a; do case \"$a\" in -i!*) printf '%s' \"$a\" > '{selected}';; esac; done; printf one;;\nesac\n",
            selected = selected.display()
        ),
    );
    let vfs = ArchiveVfs::new(config(encoding)).with_rar_search_path(dir.path());
    (dir, vfs)
}

#[test]
fn decoded_names_get_every_check_and_members_are_selected_by_the_stored_bytes() {
    let archive = fixture("dos-cp437.rar");
    let file = |name: &str| format!("Path = {name}\\nFolder = -\\nSize = 3\\n\\n");
    // Selected by the bytes 7-Zip listed, shown decoded.
    let (dir, vfs) = fake_seven_zip(&file("S\\210/\\207.TXT"), ZipNameEncoding::Cp437);
    assert_eq!(
        list(&vfs, &archive, "Sê").unwrap(),
        [("ç.TXT".to_owned(), Some(3), false)]
    );
    assert_eq!(read(&vfs, &archive, "Sê/ç.TXT", "fake"), b"one");
    assert_eq!(
        fs::read(dir.path().join("selected")).unwrap(),
        b"-i!S\x88/\x87.TXT"
    );
    // Decoding keeps `/` and `.`: a traversal stays one and is never placed outside the
    // archive's root.
    for records in [
        file("../\\210.TXT"),
        file("\\210/../../x.TXT"),
        file("/\\210.TXT"),
    ] {
        let (_dir, vfs) = fake_seven_zip(&records, ZipNameEncoding::Cp437);
        if let Ok(root) = list(&vfs, &archive, "") {
            for (name, _, _) in &root {
                assert!(
                    !name.contains(['/', '\\']) && name != ".." && name != ".",
                    "{records}: {root:?}"
                );
            }
        }
    }
    // Two stored names that decode to the same name: the byte code page 857 leaves undefined
    // becomes U+FFFD in both.
    let (_dir, vfs) = fake_seven_zip(
        &[file("a\\325"), file("a\\347")].concat(),
        ZipNameEncoding::Cp857,
    );
    match list(&vfs, &archive, "") {
        Err(VfsError::InvalidArchive { reason, .. }) => {
            assert!(reason.contains("duplicate"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    // A decoded name equal to a UTF-8 one.
    let (_dir, vfs) = fake_seven_zip(&[file("\\210"), file("ê")].concat(), ZipNameEncoding::Cp437);
    assert!(matches!(
        list(&vfs, &archive, ""),
        Err(VfsError::InvalidArchive { .. })
    ));
    // Bytes that are not UTF-8 anywhere but in a name make the listing ambiguous.
    let (_dir, vfs) = fake_seven_zip(
        "Path = x\\nFolder = -\\nSize = 3\\nMethod = \\210\\n",
        ZipNameEncoding::Cp437,
    );
    assert!(matches!(
        list(&vfs, &archive, ""),
        Err(VfsError::InvalidArchive { .. })
    ));
}

/// A `7z` that has no RAR decoders (as Debian's): `7z i` lists none, `l` and everything else
/// go to the real 7-Zip.
fn fake_decoderless_seven_zip(real: &Path) -> tempfile::TempDir {
    let dir = scratch();
    fake_tool(
        &dir.path().join("7z"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n i) printf 'Codecs:\\n 0 ED 21 LZMA2\\n\\nHashers:\\n';;\n *) exec '{}' \"$@\";;\nesac\n",
            real.display()
        ),
    );
    dir
}

#[test]
fn packed_members_without_a_rar_decoder_say_what_to_install() {
    // A 7-Zip that lists one member and fails on it like Debian's, and no unrar.
    let dir = scratch();
    fake_tool(
        &dir.path().join("7z"),
        "#!/bin/sh\ncase \"$1\" in\n l) printf 'Path = a.rar\\nType = Rar\\n\\n----------\\nPath = A.TXT\\nFolder = -\\nSize = 3\\n\\n';;\n *) echo 'ERROR: Unsupported Method : A.TXT' >&2; exit 2;;\nesac\n",
    );
    let archive = fixture("dos-plain.rar");
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    let error = read_all(&vfs, &at(&archive, "A.TXT")).unwrap_err();
    assert!(error.contains(rar::NO_DECODER_MESSAGE), "{error}");
}

#[test]
fn a_7zip_without_rar_decoders_is_passed_over_for_unrar() {
    let Some(real) = rar::detect_tools(None)
        .into_iter()
        .find(|tool| tool.kind == rar::ToolKind::SevenZip)
    else {
        return;
    };
    let Some(unrar) = rar::detect_tools(None)
        .into_iter()
        .find(|tool| tool.kind == rar::ToolKind::Unrar)
    else {
        return;
    };
    let dir = fake_decoderless_seven_zip(&real.path);
    std::os::unix::fs::symlink(&unrar.path, dir.path().join("unrar")).unwrap();
    let tools = rar::detect_tools(Some(dir.path().as_os_str()));
    assert_eq!(tools.len(), 2);
    assert!(!rar::seven_zip_decodes_rar(&tools[0]));
    for name in ["dos-plain.rar", "dos-solid.rar"] {
        let listing = rar::list_archive(
            &fixture(name),
            &tools,
            CodePage::Cp437,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(listing.tool.kind, rar::ToolKind::Unrar, "{name}");
    }
    // Reading goes through unrar, so the packed members unpack.
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    check_browse(&vfs, &fixture("dos-plain.rar"), "decoderless 7z and unrar");
}

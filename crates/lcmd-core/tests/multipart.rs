//! Multipart and self-extracting archives: browsing (listing, reading a
//! member), Unpack and Test of 7z volumes, spanned ZIP archives, RAR volume
//! sets and split files (`name.zip.001`, joined by lcmd), opened from any
//! volume, and of 7z, ZIP and RAR archives after a program. The 7z and ZIP
//! archives are made at test time with the installed 7-Zip and Info-ZIP
//! `zip` (tests that need a missing tool are skipped with a message); the
//! RAR volume sets are committed fixtures (`tests/fixtures/rar`), and the
//! self-extracting archives are small program stubs followed by an archive
//! (and, when 7-Zip ships it, a real one made with its `7zCon.sfx` module).
#![cfg(unix)]

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::archive::tool::ArchiveTool;
use lcmd_core::vfs::archive::{SevenZipFormat, is_archive_file, sfx, update_refusal, volumes};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry, rar};
use lcmd_core::{
    AddToArchive, BasicPlatform, CancelToken, DeleteFromZip, Location, TestArchive, Unpack, Vfs,
    VfsError,
};

const README: &[u8] = b"hello world\n";

fn guide() -> Vec<u8> {
    (1..=150)
        .flat_map(|line| format!("guide line {line:03}\n").into_bytes())
        .collect()
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap()
}

fn seven_zip() -> Option<ArchiveTool> {
    let tool = SevenZipFormat::default().tools().into_iter().next();
    if tool.is_none() {
        eprintln!("skipped: 7-Zip (7zz, 7z or 7za) is not installed");
    }
    tool
}

fn rar_tools() -> bool {
    let found = !rar::detect_tools(None).is_empty();
    if !found {
        eprintln!("skipped: neither 7-Zip nor unrar is installed");
    }
    found
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../lcmd-formats/tests/fixtures/rar")
        .join(name)
}

fn at(container: &Path, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(container)),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<String>, VfsError> {
    let mut names = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        names.extend(
            chunk
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })?;
    names.sort();
    Ok(names)
}

fn read_all(vfs: &ArchiveVfs, location: &Location) -> Vec<u8> {
    let mut reader = vfs.open_read(location).unwrap();
    let mut data = Vec::new();
    reader.read_to_end(&mut data).unwrap();
    data
}

/// The reason of an invalid-archive error of listing `archive`.
fn refusal(vfs: &ArchiveVfs, archive: &Path) -> String {
    match list(vfs, &at(archive, "")) {
        Err(VfsError::InvalidArchive { reason, .. }) => reason,
        other => panic!("{}: {other:?}", archive.display()),
    }
}

/// The tree every archive here holds: readme.txt and docs/guide.txt.
fn source_tree(dir: &Path) -> PathBuf {
    let source = dir.join("source");
    fs::create_dir_all(source.join("docs")).unwrap();
    fs::write(source.join("readme.txt"), README).unwrap();
    fs::write(source.join("docs/guide.txt"), guide()).unwrap();
    source
}

/// Lists the root and docs/ of `archive` and reads both files.
fn check_browse(vfs: &ArchiveVfs, archive: &Path) {
    let what = archive.display();
    assert_eq!(
        list(vfs, &at(archive, "")).unwrap(),
        ["docs", "readme.txt"],
        "{what}"
    );
    assert_eq!(
        list(vfs, &at(archive, "docs")).unwrap(),
        ["guide.txt"],
        "{what}"
    );
    assert_eq!(read_all(vfs, &at(archive, "readme.txt")), README, "{what}");
    assert_eq!(
        read_all(vfs, &at(archive, "docs/guide.txt")),
        guide(),
        "{what}"
    );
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

/// Unpacks `archive` (any volume of its set) and tests it: both succeed and
/// unpack the tree.
fn check_unpack_and_test(archive: &Path, dir: &Path) {
    let target = dir.join(format!(
        "unpacked-{}",
        archive.file_name().unwrap().to_string_lossy()
    ));
    let outcome = await_job(Unpack::new(archive, &target));
    assert_eq!(outcome, Outcome::Ok, "unpack {}", archive.display());
    assert_eq!(fs::read(target.join("readme.txt")).unwrap(), README);
    assert_eq!(fs::read(target.join("docs/guide.txt")).unwrap(), guide());
    let outcome = await_job(TestArchive::new(archive));
    assert_eq!(outcome, Outcome::Ok, "test {}", archive.display());
}

fn failure(outcome: Outcome) -> String {
    match outcome {
        Outcome::Failed(message) => message.to_string(),
        other => panic!("expected a failure: {other:?}"),
    }
}

fn run_in(dir: &Path, program: &Path, args: &[&str]) -> bool {
    Command::new(program)
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The volumes in `dir` whose names start with `prefix`, sorted.
fn volumes_in(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(prefix)
        })
        .collect();
    found.sort();
    found
}

#[test]
fn seven_zip_volumes_open_from_any_volume() {
    let Some(tool) = seven_zip() else {
        return;
    };
    let dir = scratch();
    let source = source_tree(dir.path());
    let archive = dir.path().join("set.7z");
    assert!(run_in(
        &source,
        &tool.path,
        &[
            "a",
            "-bd",
            "-y",
            "-t7z",
            "-mx0",
            "-v1k",
            "--",
            archive.to_str().unwrap(),
            "readme.txt",
            "docs"
        ],
    ));
    let parts = volumes_in(dir.path(), "set.7z.");
    assert!(parts.len() >= 3, "{parts:?}");
    let first = dir.path().join("set.7z.001");
    for part in &parts {
        let name = part.file_name().unwrap().to_string_lossy();
        assert!(is_archive_file(&name, Some(part)), "{name}");
    }
    assert_eq!(volumes::main_volume(&parts[2]), Some(first.clone()));
    let vfs = ArchiveVfs::default();
    check_browse(&vfs, &first);
    // A later volume is not opened by itself: its reason names the first.
    let reason = refusal(&vfs, &parts[1]);
    assert!(reason.contains("set.7z.001"), "{reason}");
    // Unpack and Test from a later volume take the whole set.
    check_unpack_and_test(&parts[1], dir.path());
    check_unpack_and_test(&first, dir.path());

    // A missing volume in the middle is named.
    fs::remove_file(&parts[1]).unwrap();
    let vfs = ArchiveVfs::default();
    let reason = refusal(&vfs, &first);
    assert!(reason.contains("set.7z.002"), "{reason}");
    let message = failure(await_job(Unpack::new(&first, dir.path().join("gap"))));
    assert!(message.contains("set.7z.002"), "{message}");
}

/// Pseudo-random bytes that do not compress, so `zip -s` needs volumes.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

#[test]
fn spanned_zip_archives_open_from_any_volume() {
    if seven_zip().is_none() {
        return;
    }
    let dir = scratch();
    let source = source_tree(dir.path());
    let noise = noise(150_000);
    fs::write(source.join("noise.bin"), &noise).unwrap();
    let archive = dir.path().join("span.zip");
    if !run_in(
        &source,
        Path::new("zip"),
        &[
            "-q",
            "-r",
            "-s",
            "64k",
            archive.to_str().unwrap(),
            "readme.txt",
            "docs",
            "noise.bin",
        ],
    ) {
        eprintln!("skipped: Info-ZIP zip is not installed");
        return;
    }
    let first = dir.path().join("span.z01");
    let second = dir.path().join("span.z02");
    assert!(first.exists() && second.exists());
    assert!(is_archive_file("span.z01", Some(&first)));
    assert_eq!(volumes::main_volume(&first), Some(archive.clone()));
    let vfs = ArchiveVfs::default();
    assert_eq!(
        list(&vfs, &at(&archive, "")).unwrap(),
        ["docs", "noise.bin", "readme.txt"]
    );
    assert_eq!(
        vfs.info(&at(&archive, "")).kind.as_str(),
        "archive/zip-spanned"
    );
    assert_eq!(read_all(&vfs, &at(&archive, "noise.bin")), noise);
    assert_eq!(read_all(&vfs, &at(&archive, "docs/guide.txt")), guide());
    let reason = refusal(&vfs, &first);
    assert!(reason.contains("span.zip"), "{reason}");

    let target = dir.path().join("unpacked");
    assert_eq!(await_job(Unpack::new(&second, &target)), Outcome::Ok);
    assert_eq!(fs::read(target.join("noise.bin")).unwrap(), noise);
    assert_eq!(fs::read(target.join("docs/guide.txt")).unwrap(), guide());
    assert_eq!(await_job(TestArchive::new(&first)), Outcome::Ok);
    // Adding to or deleting from it would rewrite the whole set into one file.
    let message = failure(await_job(DeleteFromZip::new(
        &archive,
        vec![PathBuf::from("readme.txt")],
    )));
    assert!(message.contains("read-only"), "{message}");

    fs::remove_file(&second).unwrap();
    let reason = refusal(&ArchiveVfs::default(), &archive);
    assert!(reason.contains("span.z02"), "{reason}");
}

fn zip_bytes() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("readme.txt", options).unwrap();
    writer.write_all(README).unwrap();
    writer.add_directory("docs/", options).unwrap();
    writer.start_file("docs/guide.txt", options).unwrap();
    writer.write_all(&guide()).unwrap();
    writer.finish().unwrap().into_inner()
}

fn tar_gz_bytes() -> Vec<u8> {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_mode(0o755);
    header.set_size(0);
    builder
        .append_data(&mut header, "docs/", std::io::empty())
        .unwrap();
    for (name, data) in [("readme.txt", README.to_vec()), ("docs/guide.txt", guide())] {
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        builder
            .append_data(&mut header, name, data.as_slice())
            .unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

/// Writes `data` as the parts `name.001`, `name.002`, … of `size` bytes.
fn split(dir: &Path, name: &str, data: &[u8], size: usize) -> Vec<PathBuf> {
    data.chunks(size)
        .enumerate()
        .map(|(index, chunk)| {
            let path = dir.join(format!("{name}.{:03}", index + 1));
            fs::write(&path, chunk).unwrap();
            path
        })
        .collect()
}

#[test]
fn split_files_are_joined_and_opened_by_their_inner_name() {
    let dir = scratch();
    for (name, data, expected) in [
        ("joined.zip", zip_bytes(), "archive/zip"),
        ("joined.tar.gz", tar_gz_bytes(), "archive/tar.gz"),
    ] {
        let parts = split(dir.path(), name, &data, 300);
        assert!(parts.len() >= 2, "{name}");
        let first = &parts[0];
        for part in &parts {
            let part_name = part.file_name().unwrap().to_string_lossy();
            assert!(is_archive_file(&part_name, Some(part)), "{part_name}");
        }
        let vfs = ArchiveVfs::default();
        check_browse(&vfs, first);
        let kind = vfs.info(&at(first, "")).kind;
        assert_eq!(kind.as_str(), expected, "{name}");
        let reason = refusal(&vfs, &parts[1]);
        assert!(reason.contains(&format!("{name}.001")), "{reason}");
        check_unpack_and_test(&parts[1], dir.path());
        assert_eq!(update_refusal(first), Some(volumes_read_only()));
    }
}

fn volumes_read_only() -> &'static str {
    lcmd_core::vfs::archive::VOLUMES_READ_ONLY_MESSAGE
}

#[test]
fn split_files_with_a_gap_name_the_missing_part() {
    let dir = scratch();
    let parts = split(dir.path(), "gap.zip", &zip_bytes(), 300);
    assert!(parts.len() >= 4);
    // A part missing in the middle; another set's later parts beside it.
    fs::remove_file(&parts[2]).unwrap();
    split(dir.path(), "other.zip", &zip_bytes(), 1000);
    let vfs = ArchiveVfs::default();
    let reason = refusal(&vfs, &parts[0]);
    assert!(reason.contains("gap.zip.003"), "{reason}");
    let message = failure(await_job(TestArchive::new(&parts[1])));
    assert!(message.contains("gap.zip.003"), "{message}");
    // A later part whose first part is missing.
    fs::remove_file(&parts[0]).unwrap();
    let reason = refusal(&vfs, &parts[1]);
    assert!(reason.contains("gap.zip.001"), "{reason}");
}

#[test]
fn a_split_file_cut_short_is_refused() {
    let dir = scratch();
    let mut parts = split(dir.path(), "short.zip", &zip_bytes(), 300);
    // The last part (with the ZIP's central directory) is gone: nothing
    // tells it from the names, the archive itself is incomplete.
    fs::remove_file(parts.pop().unwrap()).unwrap();
    let vfs = ArchiveVfs::default();
    assert!(matches!(
        list(&vfs, &at(&parts[0], "")),
        Err(VfsError::InvalidArchive { .. })
    ));
    assert!(matches!(
        await_job(Unpack::new(&parts[0], dir.path().join("out"))),
        Outcome::Failed(_)
    ));
}

/// Copies the RAR fixtures `names` into `dir`.
fn copy_fixtures(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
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
fn rar_volume_sets_open_from_any_volume() {
    if !rar_tools() {
        return;
    }
    let dir = scratch();
    for names in [
        &["vol5.part1.rar", "vol5.part2.rar", "vol5.part3.rar"][..],
        &["vol4.part1.rar", "vol4.part2.rar", "vol4.part3.rar"],
        &["old4.rar", "old4.r00", "old4.r01"],
    ] {
        let parts = copy_fixtures(dir.path(), names);
        for part in &parts {
            let name = part.file_name().unwrap().to_string_lossy();
            assert!(is_archive_file(&name, Some(part)), "{name}");
        }
        assert_eq!(volumes::main_volume(&parts[2]), Some(parts[0].clone()));
        let vfs = ArchiveVfs::default();
        check_browse(&vfs, &parts[0]);
        let reason = refusal(&vfs, &parts[1]);
        assert!(reason.contains(names[0]), "{reason}");
        check_unpack_and_test(&parts[2], dir.path());
    }
    // A missing middle volume is named before any tool runs.
    fs::remove_file(dir.path().join("vol5.part2.rar")).unwrap();
    let reason = refusal(&ArchiveVfs::default(), &dir.path().join("vol5.part1.rar"));
    assert!(reason.contains("vol5.part2.rar"), "{reason}");
    fs::remove_file(dir.path().join("old4.r00")).unwrap();
    let message = failure(await_job(TestArchive::new(dir.path().join("old4.r01"))));
    assert!(message.contains("old4.r00"), "{message}");
}

/// A folder in `dir` holding only a link to the installed `unrar`, for
/// browsing with it alone; `None` without `unrar`.
fn unrar_only(dir: &Path) -> Option<PathBuf> {
    let unrar = std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|folder| folder.join("unrar"))
        .find(|path| path.is_file())?;
    let only = dir.join("unrar-only");
    if !only.join("unrar").exists() {
        fs::create_dir_all(&only).unwrap();
        std::os::unix::fs::symlink(unrar, only.join("unrar")).unwrap();
    }
    Some(only)
}

/// Whether the installed `tool` (with `args` before the archive) accepts
/// `archive`; `None` when the tool is not installed.
fn tool_accepts(tool: &str, args: &[&str], archive: &Path) -> Option<bool> {
    let output = Command::new(tool)
        .args(args)
        .arg(archive)
        .current_dir(archive.parent().unwrap())
        .stdin(Stdio::null())
        .output()
        .ok()?;
    Some(output.status.success())
}

/// A RAR volume set whose first volume is a program (as `WinRAR` writes a
/// self-extracting multipart archive): Enter on the program runs it (no
/// archive by name), any later volume opens the set through it, and both
/// tools read the set from the program.
#[test]
fn rar_volume_sets_with_a_program_as_first_volume() {
    if !rar_tools() {
        return;
    }
    let dir = scratch();
    for (fixtures, names) in [
        (
            ["vol4.part1.rar", "vol4.part2.rar", "vol4.part3.rar"],
            ["x4.part1.exe", "x4.part2.rar", "x4.part3.rar"],
        ),
        (
            ["vol5.part1.rar", "vol5.part2.rar", "vol5.part3.rar"],
            ["x5.part01.exe", "x5.part02.rar", "x5.part03.rar"],
        ),
        (
            ["old4.rar", "old4.r00", "old4.r01"],
            ["o4.exe", "o4.r00", "o4.r01"],
        ),
    ] {
        let parts: Vec<PathBuf> = names.iter().map(|name| dir.path().join(name)).collect();
        write_sfx(
            &parts[0],
            &stub(b"MZ", 20_000),
            &fs::read(fixture(fixtures[0])).unwrap(),
        );
        for (fixture_name, part) in fixtures.iter().zip(&parts).skip(1) {
            fs::copy(fixture(fixture_name), part).unwrap();
        }
        assert!(!is_archive_file(names[0], Some(&parts[0])), "{}", names[0]);
        assert!(volumes::sfx_main(&parts[0]), "{}", names[0]);
        for part in &parts[1..] {
            let name = part.file_name().unwrap().to_string_lossy();
            assert!(is_archive_file(&name, Some(part)), "{name}");
            assert_eq!(volumes::main_volume(part), Some(parts[0].clone()), "{name}");
        }
        // The tools themselves find the later volumes after the program.
        if let Some(accepted) = tool_accepts("unrar", &["t", "-idq"], &parts[0]) {
            assert!(accepted, "unrar t {}", names[0]);
        }
        if let Some(tool) = seven_zip() {
            // `-trar` or `-trar5`, as lcmd passes it.
            let switch = sfx::seven_zip_type_switch(&parts[0]).unwrap();
            let accepted = tool_accepts(&tool.path.to_string_lossy(), &["t", &switch], &parts[0]);
            assert_eq!(accepted, Some(true), "7-Zip t {}", names[0]);
        }
        let vfs = ArchiveVfs::default();
        check_browse(&vfs, &parts[0]);
        assert_eq!(vfs.info(&at(&parts[0], "")).kind.as_str(), "archive/rar");
        let reason = refusal(&vfs, &parts[1]);
        assert!(reason.contains(names[0]), "{reason}");
        // Browsing with unrar alone too (7-Zip is tried first otherwise).
        if let Some(only) = unrar_only(dir.path()) {
            check_browse(&ArchiveVfs::default().with_rar_search_path(only), &parts[0]);
        }
        check_unpack_and_test(&parts[2], dir.path());
        assert_eq!(
            update_refusal(&parts[0]),
            Some(lcmd_core::vfs::archive::VOLUMES_READ_ONLY_MESSAGE)
        );
    }
    // A missing middle volume is named, from the program and a later volume.
    fs::remove_file(dir.path().join("x5.part02.rar")).unwrap();
    let reason = refusal(&ArchiveVfs::default(), &dir.path().join("x5.part01.exe"));
    assert!(reason.contains("x5.part02.rar"), "{reason}");
    let message = failure(await_job(TestArchive::new(
        dir.path().join("x5.part03.rar"),
    )));
    assert!(message.contains("x5.part02.rar"), "{message}");
    // A program beside a stray later volume that is no RAR set: refused as
    // no archive, not a panic or a hang.
    write_sfx(&dir.path().join("y.part1.exe"), &stub(b"MZ", 5000), b"");
    fs::copy(fixture("vol4.part2.rar"), dir.path().join("y.part2.rar")).unwrap();
    assert_eq!(
        volumes::main_volume(&dir.path().join("y.part2.rar")),
        Some(dir.path().join("y.part1.exe"))
    );
    assert!(
        list(
            &ArchiveVfs::default(),
            &at(&dir.path().join("y.part1.exe"), "")
        )
        .is_err()
    );
}

/// A program stub: a Windows program (`MZ`) or an ELF binary, and filler.
fn stub(magic: &[u8], len: usize) -> Vec<u8> {
    let mut stub = magic.to_vec();
    stub.resize(len, 0x90);
    stub
}

fn write_sfx(path: &Path, stub: &[u8], archive: &[u8]) {
    let mut file = fs::File::create(path).unwrap();
    file.write_all(stub).unwrap();
    file.write_all(archive).unwrap();
}

/// Checks a self-extracting archive at `path`: not an archive for Enter (by
/// name), browsed and unpacked as `kind` when opened as one.
fn check_sfx(path: &Path, kind: &str, dir: &Path) {
    let name = path.file_name().unwrap().to_string_lossy();
    assert!(!is_archive_file(&name, Some(path)), "{name}");
    let vfs = ArchiveVfs::default();
    check_browse(&vfs, path);
    assert_eq!(vfs.info(&at(path, "")).kind.as_str(), kind, "{name}");
    check_unpack_and_test(path, dir);
    assert_eq!(
        update_refusal(path),
        Some(lcmd_core::vfs::archive::SFX_READ_ONLY_MESSAGE)
    );
}

#[test]
fn seven_zip_archives_after_a_program_are_browsed() {
    let Some(tool) = seven_zip() else {
        return;
    };
    let dir = scratch();
    let source = source_tree(dir.path());
    let plain = dir.path().join("plain.7z");
    assert!(run_in(
        &source,
        &tool.path,
        &[
            "a",
            "-bd",
            "-y",
            "-t7z",
            "--",
            plain.to_str().unwrap(),
            "readme.txt",
            "docs"
        ],
    ));
    let archive = fs::read(&plain).unwrap();
    let setup = dir.path().join("setup.exe");
    write_sfx(&setup, &stub(b"MZ", 20_000), &archive);
    assert!(matches!(
        sfx::scan_file(&setup),
        Some(sfx::Payload::SevenZip { offset: 20_000 })
    ));
    check_sfx(&setup, "archive/7z", dir.path());
    let elf = dir.path().join("installer");
    write_sfx(&elf, &stub(b"\x7fELF", 3000), &archive);
    check_sfx(&elf, "archive/7z", dir.path());

    // A real one, made with 7-Zip's console module where it is installed.
    let module = [
        tool.path.parent().map(|dir| dir.join("7zCon.sfx")),
        Some(PathBuf::from("/usr/lib/7zip/7zCon.sfx")),
        Some(PathBuf::from("/usr/lib/p7zip/7zCon.sfx")),
        Some(PathBuf::from("/usr/libexec/7zip/7zCon.sfx")),
    ]
    .into_iter()
    .flatten()
    .find(|path| path.is_file());
    let Some(module) = module else {
        eprintln!("skipped part: 7-Zip has no 7zCon.sfx module here");
        return;
    };
    let real = dir.path().join("real-sfx");
    let mut switch = std::ffi::OsString::from("-sfx");
    switch.push(&module);
    let status = Command::new(&tool.path)
        .current_dir(&source)
        .args(["a", "-bd", "-y"])
        .arg(switch)
        .args(["--", real.to_str().unwrap(), "readme.txt", "docs"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    check_sfx(&real, "archive/7z", dir.path());
}

#[test]
fn zip_archives_after_a_program_are_browsed() {
    let dir = scratch();
    let setup = dir.path().join("setup.exe");
    write_sfx(&setup, &stub(b"MZ", 7000), &zip_bytes());
    assert_eq!(sfx::scan_file(&setup), Some(sfx::Payload::Zip));
    check_sfx(&setup, "archive/zip", dir.path());
    let message = failure(await_job(DeleteFromZip::new(
        &setup,
        vec![PathBuf::from("readme.txt")],
    )));
    assert!(message.contains("read-only"), "{message}");
    let message = failure(await_job(AddToArchive::new(
        &setup,
        vec![Location::local(
            dir.path().join("unpacked-setup.exe/readme.txt"),
        )],
        PathBuf::new(),
    )));
    assert!(message.contains("read-only"), "{message}");
}

#[test]
fn rar_archives_after_a_program_are_browsed() {
    if !rar_tools() {
        return;
    }
    let dir = scratch();
    for (magic, fixture_name, name) in [
        (&b"\x7fELF"[..], "rar5.rar", "installer"),
        (b"MZ", "rar4.rar", "setup.exe"),
    ] {
        let archive = fs::read(fixture(fixture_name)).unwrap();
        let path = dir.path().join(name);
        write_sfx(&path, &stub(magic, 9000), &archive);
        assert!(!is_archive_file(
            &path.file_name().unwrap().to_string_lossy(),
            Some(&path)
        ));
        let vfs = ArchiveVfs::default();
        assert_eq!(
            list(&vfs, &at(&path, "")).unwrap(),
            ["docs", "empty", "inner.zip", "readme.txt"],
            "{fixture_name}"
        );
        assert_eq!(read_all(&vfs, &at(&path, "readme.txt")), b"hello rar\n");
        assert_eq!(vfs.info(&at(&path, "")).kind.as_str(), "archive/rar");
        let target = dir.path().join(format!("out-{fixture_name}"));
        assert_eq!(await_job(Unpack::new(&path, &target)), Outcome::Ok);
        assert_eq!(
            fs::read(target.join("docs/deep/nested.txt")).unwrap(),
            b"nested file\n"
        );
        assert_eq!(await_job(TestArchive::new(&path)), Outcome::Ok);
    }
}

#[test]
fn programs_without_a_valid_archive_are_refused_quickly() {
    let dir = scratch();
    let vfs = ArchiveVfs::default();
    // Garbage after the program.
    let garbage = dir.path().join("garbage.exe");
    write_sfx(&garbage, &stub(b"MZ", 100), &noise(100_000));
    assert!(refusal(&vfs, &garbage).contains("invalid archive format"));
    assert!(matches!(
        await_job(Unpack::new(&garbage, dir.path().join("out"))),
        Outcome::Failed(_)
    ));
    // A ZIP archive cut short after the program.
    let zip = zip_bytes();
    let cut = dir.path().join("cut.exe");
    write_sfx(&cut, &stub(b"MZ", 100), &zip[..zip.len() / 2]);
    assert!(sfx::scan_file(&cut).is_none());
    assert!(refusal(&vfs, &cut).contains("invalid archive format"));
    // A RAR archive whose headers are damaged.
    let mut rar5 = fs::read(fixture("rar5.rar")).unwrap();
    rar5[10] ^= 0xFF;
    let damaged = dir.path().join("damaged.exe");
    write_sfx(&damaged, &stub(b"MZ", 100), &rar5);
    assert!(sfx::scan_file(&damaged).is_none());
    // An archive behind a program larger than the scan: not looked for, in
    // bounded time.
    let huge = dir.path().join("huge.exe");
    let size = usize::try_from(sfx::SCAN_LIMIT).unwrap() + 1000;
    write_sfx(
        &huge,
        &stub(b"MZ", size),
        &fs::read(fixture("rar5.rar")).unwrap(),
    );
    let started = Instant::now();
    assert!(refusal(&vfs, &huge).contains("invalid archive format"));
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// Members named to climb out (`../evil.txt`), absolute ones and `a/../b.txt`.
const HOSTILE: [(&str, &[u8]); 3] = [
    ("../evil.txt", b"evil"),
    ("/abs.txt", b"abs"),
    ("a/../b.txt", b"b"),
];

fn hostile_zip() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in HOSTILE {
        writer.start_file(name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// A TAR (gzip) with the [`HOSTILE`] names written into the headers as they
/// are (the `tar` crate refuses to write them itself).
fn hostile_tar_gz() -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in HOSTILE {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.set_cksum();
        tar.extend_from_slice(header.as_bytes());
        let mut block = data.to_vec();
        block.resize(512, 0);
        tar.extend(block);
    }
    tar.extend(vec![0_u8; 1024]);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&tar).unwrap();
    encoder.finish().unwrap()
}

/// Lists `archive` with the [`HOSTILE`] members under their safe names, and
/// unpacks it into `dir/out-…`, writing nothing outside that folder.
fn check_hostile(archive: &Path, dir: &Path) {
    let what = archive.display();
    let outside = lcmd_core::vfs::archive::member_names::outside_folder_name();
    let vfs = ArchiveVfs::default();
    let mut root = list(&vfs, &at(archive, "")).unwrap();
    root.sort();
    let mut expected = vec![outside.clone(), "abs.txt".to_owned(), "b.txt".to_owned()];
    expected.sort();
    assert_eq!(root, expected, "{what}");
    assert_eq!(
        read_all(&vfs, &at(archive, &format!("{outside}/evil.txt"))),
        b"evil",
        "{what}"
    );
    let before = fs::read_dir(dir).unwrap().count();
    let target = dir.join(format!(
        "out-{}",
        archive.file_name().unwrap().to_string_lossy()
    ));
    assert_eq!(
        await_job(Unpack::new(archive, &target)),
        Outcome::Ok,
        "{what}"
    );
    assert_eq!(
        fs::read(target.join(&outside).join("evil.txt")).unwrap(),
        b"evil"
    );
    assert_eq!(fs::read(target.join("abs.txt")).unwrap(), b"abs");
    assert_eq!(fs::read(target.join("b.txt")).unwrap(), b"b");
    // Only the target folder is new next to the archive.
    assert_eq!(fs::read_dir(dir).unwrap().count(), before + 1, "{what}");
    assert!(!dir.join("evil.txt").exists());
    assert!(!dir.parent().unwrap().join("evil.txt").exists());
}

#[test]
fn hostile_names_in_split_and_self_extracting_archives_stay_inside() {
    let dir = scratch();
    // Split files joined by lcmd.
    for (name, data) in [
        ("hostile.zip", hostile_zip()),
        ("hostile.tar.gz", hostile_tar_gz()),
    ] {
        let sub = dir.path().join(format!("split-{name}"));
        fs::create_dir_all(&sub).unwrap();
        let parts = split(&sub, name, &data, 64);
        assert!(parts.len() >= 2, "{name}");
        check_hostile(&parts[0], &sub);
    }
    // A ZIP archive after a program.
    let sub = dir.path().join("sfx");
    fs::create_dir_all(&sub).unwrap();
    let setup = sub.join("setup.exe");
    write_sfx(&setup, &stub(b"MZ", 7000), &hostile_zip());
    check_hostile(&setup, &sub);
}

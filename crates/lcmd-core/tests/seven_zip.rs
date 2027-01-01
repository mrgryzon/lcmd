//! Read-only 7z browsing through the external 7-Zip. The archives are created at test
//! time with the installed `7z`/`7za`/`7zz`; without one every test is skipped with a
//! message.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use lcmd_core::location::ArchivePath;
use lcmd_core::property::{PropertyValue, keys as standard_keys};
use lcmd_core::vfs::archive::keys;
use lcmd_core::vfs::archive::tool::ArchiveTool;
use lcmd_core::vfs::archive::{SevenZipFormat, is_archive_name};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{
    Answer, ArchivesConfig, BasicPlatform, CancelToken, Copy, CopyOptions, Entry, FsKind, JobEvent,
    JobManager, JobState, Location, Outcome, Vfs, VfsError,
};

fn seven_zip() -> Option<ArchiveTool> {
    let tool = SevenZipFormat::default().tools().into_iter().next();
    if tool.is_none() {
        eprintln!("skipped: 7-Zip (7zz, 7z or 7za) is not installed");
    }
    tool
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap()
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn names(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect()
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut reader = vfs.open_read(location).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Runs `7z a <archive> <args> -- <members>` in `source`.
fn pack(tool: &ArchiveTool, source: &Path, archive: &Path, args: &[&str], members: &[&str]) {
    let status = Command::new(&tool.path)
        .current_dir(source)
        .args(["a", "-bd", "-y", "-t7z"])
        .args(args)
        .arg("--")
        .arg(archive)
        .args(members)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "7z a {}", archive.display());
}

fn write(path: &Path, contents: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A tree with nested folders, an empty folder and file, and names 7-Zip or a shell
/// could misread.
fn source_tree(dir: &Path) -> PathBuf {
    let source = dir.join("source");
    write(&source.join("readme.txt"), b"hello 7z\n");
    write(&source.join("docs/guide.txt"), b"guide text\n");
    write(&source.join("docs/deep/nested.txt"), b"nested file\n");
    write(&source.join("docs/zażółć.txt"), b"unicode name\n");
    write(&source.join("with space.txt"), b"spaces\n");
    write(&source.join("-dash.txt"), b"dash\n");
    write(&source.join("@list.txt"), b"not a list file\n");
    write(&source.join("a*b?.txt"), b"wildcards\n");
    write(&source.join("empty.bin"), b"");
    fs::create_dir_all(source.join("empty-dir")).unwrap();
    // `b.txt` at the root and deeper: selecting one must not select the other.
    write(&source.join("b.txt"), b"root b\n");
    write(&source.join("docs/b.txt"), b"docs b\n");
    let set = |path: &Path| {
        let status = Command::new("touch")
            .args(["-d", "2020-01-02 03:04:05 UTC"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    };
    set(&source.join("readme.txt"));
    fs::set_permissions(source.join("readme.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    source
}

const ALL: &[&str] = &["."];

#[test]
#[allow(clippy::too_many_lines)]
fn lists_nested_folders_and_reads_members() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = source_tree(dir.path());
    let archive = dir.path().join("a.7z");
    pack(&tool, &source, &archive, &[], ALL);
    let vfs = ArchiveVfs::default();
    let container = Location::local(&archive);
    assert_eq!(
        vfs.info(&at(&container, "")).kind,
        FsKind::from_static("archive/7z")
    );
    let root = list(&vfs, &at(&container, "")).unwrap();
    assert_eq!(
        names(&root),
        [
            "-dash.txt",
            "@list.txt",
            "a*b?.txt",
            "b.txt",
            "docs",
            "empty-dir",
            "empty.bin",
            "readme.txt",
            "with space.txt"
        ]
    );
    let by_name = |entries: &[Entry], name: &str| -> Entry {
        entries.iter().find(|e| e.name == name).unwrap().clone()
    };
    let readme = by_name(&root, "readme.txt");
    assert_eq!(readme.size, Some(9));
    assert_eq!(
        readme
            .modified
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_577_934_245,
        "times are UTC whatever the local zone"
    );
    assert!(readme.attrs.readonly);
    assert_eq!(readme.attrs.unix_mode, None, "modes are never applied");
    assert_eq!(
        readme.property(standard_keys::UNIX_MODE),
        Some(PropertyValue::Mode(0o100_640))
    );
    assert_eq!(
        readme.property(keys::CRC32),
        Some(PropertyValue::UInt(u64::from(crc32fast::hash(
            b"hello 7z\n"
        ))))
    );
    assert!(matches!(
        readme.property(keys::METHOD),
        Some(PropertyValue::Text(method)) if method.starts_with("LZMA")
    ));
    assert_eq!(
        readme.property(keys::ENCRYPTED),
        Some(PropertyValue::Bool(false))
    );
    // Solid archive: the block's packed size is not any one member's.
    assert_eq!(readme.property(keys::COMPRESSED_SIZE), None);
    assert!(by_name(&root, "docs").is_dir());
    assert!(by_name(&root, "empty-dir").is_dir());
    assert_eq!(list(&vfs, &at(&container, "empty-dir")).unwrap().len(), 0);
    assert_eq!(
        names(&list(&vfs, &at(&container, "docs")).unwrap()),
        ["b.txt", "deep", "guide.txt", "zażółć.txt"]
    );
    for (member, contents) in [
        ("readme.txt", &b"hello 7z\n"[..]),
        ("docs/deep/nested.txt", b"nested file\n"),
        ("docs/zażółć.txt", b"unicode name\n"),
        ("with space.txt", b"spaces\n"),
        ("-dash.txt", b"dash\n"),
        ("@list.txt", b"not a list file\n"),
        ("a*b?.txt", b"wildcards\n"),
        ("b.txt", b"root b\n"),
        ("docs/b.txt", b"docs b\n"),
        ("empty.bin", b""),
    ] {
        assert_eq!(
            read_all(&vfs, &at(&container, member)).unwrap(),
            contents,
            "{member}"
        );
    }
    // Seeking back re-reads the member.
    let mut reader = vfs.open_read(&at(&container, "docs/guide.txt")).unwrap();
    reader.seek(SeekFrom::Start(6)).unwrap();
    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "text\n");
    reader.seek(SeekFrom::Start(0)).unwrap();
    let mut head = [0u8; 5];
    reader.read_exact(&mut head).unwrap();
    assert_eq!(&head, b"guide");
    // Missing members and folders.
    assert!(matches!(
        vfs.stat(&at(&container, "missing")),
        Err(VfsError::NotFound(_))
    ));
    assert!(read_all(&vfs, &at(&container, "docs")).is_err());
}

#[test]
fn archive_names_starting_with_dash_or_at_are_paths() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = dir.path().join("source");
    write(&source.join("f.txt"), b"content\n");
    for name in ["-x.7z", "@x.7z"] {
        let archive = dir.path().join(name);
        pack(&tool, &source, &archive, &[], &["f.txt"]);
        let container = Location::local(&archive);
        assert_eq!(
            names(&list(&ArchiveVfs::default(), &at(&container, "")).unwrap()),
            ["f.txt"]
        );
        assert_eq!(
            read_all(&ArchiveVfs::default(), &at(&container, "f.txt")).unwrap(),
            b"content\n"
        );
    }
}

#[test]
fn non_solid_members_report_their_own_compressed_size() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = dir.path().join("source");
    write(&source.join("a.txt"), &b"aaaa".repeat(1000));
    write(&source.join("b.txt"), b"b");
    let archive = dir.path().join("ns.7z");
    pack(&tool, &source, &archive, &["-ms=off"], ALL);
    let root = list(&ArchiveVfs::default(), &at(&Location::local(&archive), "")).unwrap();
    for entry in &root {
        assert!(
            matches!(entry.property(keys::COMPRESSED_SIZE), Some(PropertyValue::Size(n)) if n > 0),
            "{}",
            entry.name.to_string_lossy()
        );
    }
}

/// The password problem of reading `location`, if that is why it fails.
fn password_problem(vfs: &ArchiveVfs, location: &Location) -> Option<lcmd_core::PasswordError> {
    let error = match vfs.open_read(location) {
        Ok(mut reader) => {
            let mut out = Vec::new();
            match reader.read_to_end(&mut out) {
                Ok(_) => return None,
                Err(error) => VfsError::from_io(location, error),
            }
        }
        Err(error) => error,
    };
    error.password().cloned()
}

#[test]
fn encrypted_7z_content_and_names_open_with_the_password() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = dir.path().join("source");
    write(&source.join("secret.txt"), b"secret\n");
    write(&source.join("plain.txt"), b"plain\n");
    let content = dir.path().join("content.7z");
    pack(&tool, &source, &content, &["-psecret"], &["secret.txt"]);
    let headers = dir.path().join("headers.7z");
    pack(&tool, &source, &headers, &["-psecret", "-mhe=on"], ALL);
    let vfs = ArchiveVfs::default();
    let started = Instant::now();
    let cancel = CancelToken::default();
    let wrong = lcmd_core::Password::new("hunter2-wrong");
    let right = lcmd_core::Password::new("secret");

    // File data encrypted: listed; reading needs the password.
    let container = Location::local(&content);
    let root = list(&vfs, &at(&container, "")).unwrap();
    assert_eq!(names(&root), ["secret.txt"]);
    assert_eq!(
        root[0].property(keys::ENCRYPTED),
        Some(PropertyValue::Bool(true))
    );
    let member = at(&container, "secret.txt");
    assert_eq!(vfs.needs_password(&member), Some(container.clone()));
    assert_eq!(
        password_problem(&vfs, &member),
        Some(lcmd_core::PasswordError::required(&container))
    );
    let error = vfs.check_password(&container, &wrong, &cancel).unwrap_err();
    assert_eq!(
        error.password(),
        Some(&lcmd_core::PasswordError::wrong(&container)),
        "{error}"
    );
    assert!(!error.to_string().contains("hunter2"), "{error}");
    vfs.remember_password(&container, wrong.clone());
    assert_eq!(
        password_problem(&vfs, &member),
        Some(lcmd_core::PasswordError::wrong(&container))
    );
    vfs.check_password(&container, &right, &cancel).unwrap();
    assert_eq!(read_all(&vfs, &member).unwrap(), b"secret\n");

    // Names encrypted too: listing needs the password first.
    let container = Location::local(&headers);
    let error = list(&vfs, &at(&container, "")).unwrap_err();
    assert_eq!(
        error.password(),
        Some(&lcmd_core::PasswordError::required(&container)),
        "{error}"
    );
    let error = vfs.check_password(&container, &wrong, &cancel).unwrap_err();
    assert_eq!(
        error.password(),
        Some(&lcmd_core::PasswordError::wrong(&container)),
        "{error}"
    );
    vfs.check_password(&container, &right, &cancel).unwrap();
    assert_eq!(
        names(&list(&vfs, &at(&container, "")).unwrap()),
        ["plain.txt", "secret.txt"]
    );
    assert_eq!(
        read_all(&vfs, &at(&container, "secret.txt")).unwrap(),
        b"secret\n"
    );
    // Forgetting the passwords drops the index listed with one.
    vfs.forget_passwords();
    assert!(
        list(&vfs, &at(&container, ""))
            .unwrap_err()
            .password()
            .is_some()
    );
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "no password prompt may block"
    );
}

#[test]
fn links_are_refused() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = dir.path().join("source");
    write(&source.join("target.txt"), b"target\n");
    std::os::unix::fs::symlink("target.txt", source.join("link")).unwrap();
    let archive = dir.path().join("links.7z");
    pack(&tool, &source, &archive, &["-snl"], ALL);
    let error = list(&ArchiveVfs::default(), &at(&Location::local(&archive), ""))
        .unwrap_err()
        .to_string();
    assert!(error.contains("links are not supported"), "{error}");
}

#[test]
fn limits_apply_to_7z() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = source_tree(dir.path());
    let archive = dir.path().join("a.7z");
    pack(&tool, &source, &archive, &[], ALL);
    let container = Location::local(&archive);
    for config in [
        ArchivesConfig {
            max_entries: 3,
            ..ArchivesConfig::default()
        },
        ArchivesConfig {
            max_entry_bytes: 8,
            ..ArchivesConfig::default()
        },
        ArchivesConfig {
            max_total_bytes: 20,
            ..ArchivesConfig::default()
        },
    ] {
        let error = list(&ArchiveVfs::new(config), &at(&container, ""))
            .unwrap_err()
            .to_string();
        assert!(error.contains("limit"), "{error}");
    }
    // A highly compressible member exceeds the ratio limit.
    let bomb_source = dir.path().join("bomb");
    write(&bomb_source.join("zeros"), &vec![0; 4 * 1024 * 1024]);
    let bomb = dir.path().join("bomb.7z");
    pack(&tool, &bomb_source, &bomb, &["-mx=9"], ALL);
    let config = ArchivesConfig {
        max_compression_ratio: 10,
        ..ArchivesConfig::default()
    };
    let error = list(&ArchiveVfs::new(config), &at(&Location::local(&bomb), ""))
        .unwrap_err()
        .to_string();
    assert!(error.contains("ratio limit"), "{error}");
}

#[test]
fn volumes_open_whole_and_nested_archives_are_refused_cleanly() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = source_tree(dir.path());
    let split = dir.path().join("split.7z");
    pack(&tool, &source, &split, &["-v100b"], ALL);
    let first = dir.path().join("split.7z.001");
    assert!(first.exists());
    // The first volume opens the whole set (tests/multipart.rs has more).
    let joined = list(&ArchiveVfs::default(), &at(&Location::local(&first), "")).unwrap();
    let single = dir.path().join("single.7z");
    pack(&tool, &source, &single, &[], ALL);
    let whole = list(&ArchiveVfs::default(), &at(&Location::local(&single), "")).unwrap();
    assert_ne!(names(&whole), Vec::<String>::new());
    assert_eq!(names(&joined), names(&whole));
    // Renamed, the first volume is still not joined or misread.
    let renamed = dir.path().join("renamed.7z");
    fs::copy(&first, &renamed).unwrap();
    assert!(list(&ArchiveVfs::default(), &at(&Location::local(&renamed), "")).is_err());

    // A 7z inside a ZIP needs a local path for the tool.
    let inner = dir.path().join("inner.7z");
    pack(&tool, &source, &inner, &[], &["readme.txt"]);
    let outer = dir.path().join("outer.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&outer).unwrap());
    zip.start_file("inner.7z", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&fs::read(&inner).unwrap()).unwrap();
    zip.finish().unwrap();
    let nested = at(&Location::local(&outer), "inner.7z");
    let registry = VfsRegistry::default();
    assert_eq!(
        registry.info(&at(&nested, "")).kind,
        FsKind::from_static("archive/7z"),
        "described by name without decompressing"
    );
    let error = list(&ArchiveVfs::default(), &at(&nested, ""))
        .unwrap_err()
        .to_string();
    assert!(error.contains("must be unpacked first"), "{error}");
}

#[test]
fn a_missing_tool_gives_a_clear_message() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = source_tree(dir.path());
    let archive = dir.path().join("a.7z");
    pack(&tool, &source, &archive, &[], ALL);
    let empty = scratch();
    let vfs = ArchiveVfs::default().with_seven_zip_search_path(empty.path());
    let error = list(&vfs, &at(&Location::local(&archive), ""))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("7z browsing needs 7-Zip installed"),
        "{error}"
    );
    // One clear sentence, not an "invalid archive" error: the archive is fine.
    assert!(!error.contains("invalid archive"), "{error}");
}

#[test]
fn names_are_recognised() {
    assert!(is_archive_name("a.7z"));
    assert!(is_archive_name("A.7Z"));
    assert!(!is_archive_name(".7z"));
    assert!(!is_archive_name("a.7z.001"));
}

/// Creates an executable script standing in for 7-Zip (see `tests/rar.rs` for why a
/// child shell writes it).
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

/// A real 7z archive (only its signature matters to the fake tool).
fn any_archive(dir: &Path) -> Option<PathBuf> {
    let tool = seven_zip()?;
    let source = dir.join("src");
    write(&source.join("x"), b"x");
    let archive = dir.join("a.7z");
    pack(&tool, &source, &archive, &[], ALL);
    Some(archive)
}

fn process_gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn hostile_listings_are_rejected() {
    let dir = scratch();
    let Some(archive) = any_archive(dir.path()) else {
        return;
    };
    let tools = scratch();
    let fake = tools.path().join("7z");
    let vfs = ArchiveVfs::default().with_seven_zip_search_path(tools.path());
    // Names that are not safe as listed are shown under safe names
    // (`member_names`), not refused.
    let outside = lcmd_core::vfs::archive::member_names::outside_folder_name();
    for (listing, folder, name) in [
        (
            "Path = ../evil\nSize = 1\nAttributes = A\n",
            outside.as_str(),
            "evil",
        ),
        (
            "Path = /etc/passwd\nSize = 1\nAttributes = A\n",
            "etc",
            "passwd",
        ),
        ("Path = a\\\\b\nSize = 1\nAttributes = A\n", "a\\b", ""),
    ] {
        fake_tool(
            &fake,
            &format!("#!/bin/sh\ncase \"$1\" in\n l) printf -- '{listing}';;\nesac\n"),
        );
        let vfs = vfs.with_config(ArchivesConfig::default());
        let container = Location::local(&archive);
        assert_eq!(
            names(&list(&vfs, &at(&container, "")).unwrap()),
            [folder],
            "{listing}"
        );
        if !name.is_empty() {
            assert_eq!(names(&list(&vfs, &at(&container, folder)).unwrap()), [name]);
        }
    }
    for (listing, expect) in [
        (
            "Path = tab\\there\nSize = 1\nAttributes = A\n",
            "unsafe archive path",
        ),
        (
            "Path = dev\nSize = 0\nAttributes = A crw-rw-rw-\n",
            "special files",
        ),
        (
            "Path = x\nSize = 1\nAttributes = A\nSize = 0\n",
            "ambiguous",
        ),
        (
            "Path = x\nSize = 1\nAttributes = A\n\nPath = x\nSize = 1\nAttributes = A\n",
            "duplicate",
        ),
        (
            "Path = huge\nSize = 99999999999999\nAttributes = A\n",
            "limit exceeded",
        ),
    ] {
        fake_tool(
            &fake,
            &format!("#!/bin/sh\ncase \"$1\" in\n l) printf -- '{listing}';;\nesac\n"),
        );
        // A fresh file system for each listing (the index is cached by archive).
        let error = list(
            &vfs.with_config(ArchivesConfig::default()),
            &at(&Location::local(&archive), ""),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(expect), "{listing}: {error}");
    }
}

#[test]
fn cancelling_a_listing_or_read_kills_the_tool() {
    let dir = scratch();
    let Some(archive) = any_archive(dir.path()) else {
        return;
    };
    let tools = scratch();
    let pid_file = tools.path().join("pid");
    fake_tool(
        &tools.path().join("7z"),
        &format!(
            "#!/bin/sh\necho $$ > '{pid}'\ncase \"$1\" in\n l) if [ -e '{pid}.list' ]; then exec sleep 60; fi; printf -- 'Path = big.bin\\nSize = 10\\nAttributes = A\\n';;\n e) printf abc; exec sleep 60;;\nesac\n",
            pid = pid_file.display()
        ),
    );
    let vfs = ArchiveVfs::default().with_seven_zip_search_path(tools.path());
    let location = at(&Location::local(&archive), "big.bin");
    let cancel = CancelToken::default();
    let mut reader = vfs.open_read_with_cancel(&location, &cancel).unwrap();
    let mut first = [0u8; 3];
    reader.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"abc");
    let pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!process_gone(pid), "tool should still be running");
    let canceller = cancel.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        canceller.cancel();
    });
    let started = Instant::now();
    let mut rest = [0u8; 7];
    assert!(reader.read_exact(&mut rest).is_err());
    assert!(started.elapsed() < Duration::from_secs(10));
    handle.join().unwrap();
    drop(reader);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !process_gone(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(process_gone(pid), "the tool must be gone after cancel");

    // A listing that never ends is cancelled too.
    fs::write(format!("{}.list", pid_file.display()), b"").unwrap();
    let vfs = vfs.with_config(ArchivesConfig::default());
    let cancel = CancelToken::default();
    let canceller = cancel.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        canceller.cancel();
    });
    let started = Instant::now();
    let result = vfs.read_dir(&at(&Location::local(&archive), ""), &cancel, &mut |_| {});
    assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    handle.join().unwrap();
}

#[test]
fn a_member_the_tool_does_not_deliver_is_an_error() {
    let dir = scratch();
    let Some(archive) = any_archive(dir.path()) else {
        return;
    };
    let tools = scratch();
    fake_tool(
        &tools.path().join("7z"),
        "#!/bin/sh\ncase \"$1\" in\n l) printf -- 'Path = f\\nSize = 3\\nAttributes = A\\n\\nPath = g\\nSize = 3\\nAttributes = A\\nCRC = 00000000\\n\\nPath = h\\nSize = 3\\nAttributes = A\\n';;\n e) case \"$*\" in *-i!f*) printf abc; echo 'ERROR: Data Error : f' >&2; exit 2;; *-i!g*) printf abc;; *) printf abcd;; esac;;\nesac\n",
    );
    let vfs = ArchiveVfs::default().with_seven_zip_search_path(tools.path());
    let container = Location::local(&archive);
    let error = read_all(&vfs, &at(&container, "f")).unwrap_err();
    assert!(error.contains("Data Error"), "{error}");
    let error = read_all(&vfs, &at(&container, "g")).unwrap_err();
    assert!(error.contains("CRC mismatch"), "{error}");
    let error = read_all(&vfs, &at(&container, "h")).unwrap_err();
    assert!(error.contains("more data than the listed size"), "{error}");
}

/// The installed 7-Zip behind a script that notes each run in the file `runs`.
fn noting_tool(tool: &ArchiveTool, dir: &Path) -> PathBuf {
    let runs = dir.join("runs");
    fake_tool(
        &dir.join("7z"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\nexec '{}' \"$@\"\n",
            runs.display(),
            tool.path.display()
        ),
    );
    runs
}

/// Reads `members` in the order of the archive in one pass.
fn read_in_a_pass(
    vfs: &ArchiveVfs,
    container: &Location,
    members: &[&str],
) -> Result<Vec<(String, Vec<u8>)>, VfsError> {
    let cancel = CancelToken::default();
    let pass = vfs
        .start_pass(container, members.iter().map(Path::new), &cancel)
        .expect("a pass");
    let mut members = members.to_vec();
    members.sort_by_key(|member| pass.place(Path::new(member)));
    members
        .into_iter()
        .map(|member| {
            let mut data = Vec::new();
            vfs.open_read_with_cancel(&at(container, member), &cancel)?
                .read_to_end(&mut data)
                .map_err(|error| VfsError::from_io(container, error))?;
            Ok((member.to_owned(), data))
        })
        .collect()
}

#[test]
fn a_solid_archive_is_unpacked_by_one_run_of_the_tool() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = dir.path().join("src");
    // Names Windows does not allow, which the tool never gets to write.
    let members = ["a:b", "con", "dot.", "d?/in", "empty", "plain.txt"];
    for member in members {
        let contents = if member == "empty" { "" } else { member };
        write(&source.join(member), contents.repeat(5000).as_bytes());
    }
    let archive = dir.path().join("solid.7z");
    pack(&tool, &source, &archive, &["-ms=on"], ALL);
    let tools = scratch();
    let runs = noting_tool(&tool, tools.path());
    let vfs = ArchiveVfs::default().with_seven_zip_search_path(tools.path());
    let container = Location::local(&archive);
    let read = read_in_a_pass(&vfs, &container, &members).unwrap();
    assert_eq!(read.len(), members.len());
    for (member, data) in read {
        let expected = fs::read(source.join(&member)).unwrap();
        assert!(data == expected, "{member}");
    }
    assert_eq!(fs::read_to_string(&runs).unwrap(), "l\ne\n");
    // A few small files are not worth decoding everything.
    let few = [Path::new("empty"), Path::new("con")];
    assert!(
        vfs.start_pass(&container, few, &CancelToken::default())
            .is_none()
    );
}

#[test]
fn a_pass_over_an_encrypted_archive_reports_the_password() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = dir.path().join("src");
    let members = ["one", "two"];
    for member in members {
        write(&source.join(member), member.repeat(5000).as_bytes());
    }
    let archive = dir.path().join("enc.7z");
    pack(&tool, &source, &archive, &["-ms=on", "-psecret"], ALL);
    let vfs = ArchiveVfs::default();
    let container = Location::local(&archive);
    let problem = |vfs: &ArchiveVfs| {
        let error = read_in_a_pass(vfs, &container, &members).unwrap_err();
        error.password().map(|problem| problem.wrong)
    };
    assert_eq!(problem(&vfs), Some(false));
    vfs.remember_password(&container, lcmd_core::Password::new("wrong"));
    assert_eq!(problem(&vfs), Some(true));
    vfs.remember_password(&container, lcmd_core::Password::new("secret"));
    let read = read_in_a_pass(&vfs, &container, &members).unwrap();
    for (member, data) in read {
        assert!(data == member.repeat(5000).as_bytes(), "{member}");
    }
}

/// Runs `copy` with `registry`, overwriting on every conflict.
fn run_copy(registry: VfsRegistry, copy: Copy) -> Outcome {
    let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(copy);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                let _ = reply.send(Answer::Overwrite);
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

/// F5 reads in the order of the panel, not in that of the archive.
#[test]
fn files_of_a_solid_archive_are_copied_by_one_run_of_the_tool() {
    let Some(tool) = seven_zip() else { return };
    let dir = scratch();
    let source = dir.path().join("src");
    let members = [
        "A.txt",
        "a.txt",
        "b.bin",
        "empty",
        "folder/c.txt",
        "folder/d.dat",
        "z.txt",
    ];
    for member in members {
        let contents = if member == "empty" { "" } else { member };
        write(&source.join(member), contents.repeat(5000).as_bytes());
    }
    for password in [None, Some("secret")] {
        let archive = dir
            .path()
            .join(format!("{}.7z", password.unwrap_or("plain")));
        let switch = password.map(|password| format!("-p{password}"));
        let mut switches = vec!["-ms=on"];
        switches.extend(switch.as_deref());
        pack(&tool, &source, &archive, &switches, ALL);
        let tools = scratch();
        let runs = noting_tool(&tool, tools.path());
        let registry = VfsRegistry::default();
        registry.add_archive_format(Arc::new(SevenZipFormat::with_search_path(tools.path())));
        let container = Location::local(&archive);
        if let Some(password) = password {
            registry
                .archives()
                .remember_password(&container, lcmd_core::Password::new(password));
        }
        let target = dir
            .path()
            .join(format!("out-{}", password.unwrap_or("plain")));
        // In the way of one of them.
        write(&target.join("b.bin"), b"old");
        let sources = ["z.txt", "folder", "empty", "b.bin", "a.txt", "A.txt"]
            .map(|member| at(&container, member));
        let mut copy = Copy::new(sources.to_vec(), Location::local(&target));
        // Reads every file a second time.
        copy.options = CopyOptions {
            verify: true,
            ..CopyOptions::default()
        };
        assert_eq!(run_copy(registry, copy), Outcome::Ok);
        for member in members {
            let copied = fs::read(target.join(member)).unwrap();
            assert!(copied == fs::read(source.join(member)).unwrap(), "{member}");
        }
        assert_eq!(fs::read_to_string(&runs).unwrap(), "l\ne\n", "{password:?}");
    }
}

/// Cancel while the files before a wanted one are passed over.
#[test]
fn cancelling_a_copy_that_passes_over_files_ends_it_and_the_tool() {
    let dir = scratch();
    let Some(archive) = any_archive(dir.path()) else {
        return;
    };
    let tools = scratch();
    let pid_file = tools.path().join("pid");
    // The tool prints the start of the first file and then nothing more.
    fake_tool(
        &tools.path().join("7z"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n l) printf -- 'Path = a\\nSize = 100000\\nAttributes = A\\nCRC = 00000000\\nBlock = 0\\n\\nPath = b\\nSize = 3\\nAttributes = A\\nCRC = 00000000\\nBlock = 0\\n';;\n e) echo $$ > '{pid}'; printf abc; exec sleep 600;;\nesac\n",
            pid = pid_file.display()
        ),
    );
    let registry = VfsRegistry::default();
    registry.add_archive_format(Arc::new(SevenZipFormat::with_search_path(tools.path())));
    let container = Location::local(&archive);
    let target = scratch();
    let copy = Copy::new(
        vec![at(&container, "b"), at(&container, "a")],
        Location::local(target.path()),
    );
    let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(copy);
    let deadline = Instant::now() + Duration::from_secs(60);
    let pid: u32 = loop {
        assert!(Instant::now() < deadline, "the tool did not start");
        if let Ok(text) = fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse()
        {
            break pid;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let started = Instant::now();
    manager.cancel(id);
    let outcome = loop {
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(Duration::from_secs(60)).unwrap()
        {
            break outcome;
        }
    };
    assert!(matches!(outcome, Outcome::Cancelled), "{outcome:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    while !process_gone(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(process_gone(pid), "the tool must be gone after cancel");
}

//! Read-only RAR support through external tools (7z / unrar). The fixtures are tiny stored
//! archives assembled by `tests/fixtures/rar/gen_fixtures.py` (the `rar` tool is not available).
//! These tests need `7z` and `unrar` on PATH; they are meant to run in the test container.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lcmd_formats::ArchivesConfig;
use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::rar;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, Location, Vfs, VfsError, WriteOpts};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/rar")
        .join(name)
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

fn list(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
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

fn read_all(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut reader = vfs.open_read(location).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// A directory containing only the named tools (symlinks to the real binaries).
fn tool_dir(tools: &[&str]) -> Option<tempfile::TempDir> {
    let dir = scratch();
    for tool in tools {
        let real = rar::detect_tools(None)
            .into_iter()
            .find(|t| t.path.file_name().is_some_and(|n| n == *tool))?;
        std::os::unix::fs::symlink(real.path, dir.path().join(tool)).unwrap();
    }
    Some(dir)
}

/// Creates an executable script standing in for a RAR tool.
///
/// A child shell writes the file so that this process never holds it open for writing. Tests run
/// in parallel: a child spawned by another test would inherit that descriptor until its `exec`,
/// and running the script in that window fails with "Text file busy".
fn fake_tool(path: &Path, script: &str) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    // The temporary `ChildStdin` is closed at the end of the statement, which ends `cat`.
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
}

fn with_tools(tools: &[&str]) -> Option<(tempfile::TempDir, ArchiveVfs)> {
    let dir = tool_dir(tools)?;
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    Some((dir, vfs))
}

fn check_browse(vfs: &ArchiveVfs, archive: &str) {
    let container = Location::local(fixture(archive));
    let root = list(vfs, &at(&container, "")).unwrap();
    assert_eq!(
        names(&root),
        ["docs", "empty", "inner.zip", "readme.txt"],
        "{archive}"
    );
    let readme = root.iter().find(|e| e.name == "readme.txt").unwrap();
    assert_eq!(readme.size, Some(10));
    assert!(readme.modified.is_some(), "dates are listed");
    assert!(readme.attrs.readonly);
    assert!(root.iter().find(|e| e.name == "docs").unwrap().is_dir());
    assert!(root.iter().find(|e| e.name == "empty").unwrap().is_dir());
    let docs = list(vfs, &at(&container, "docs")).unwrap();
    assert_eq!(names(&docs), ["deep", "guide.txt", "zażółć.txt"]);
    let deep = list(vfs, &at(&container, "docs/deep")).unwrap();
    assert_eq!(names(&deep), ["nested.txt"]);
    assert_eq!(
        read_all(vfs, &at(&container, "docs/deep/nested.txt")).unwrap(),
        b"nested file\n"
    );
    assert_eq!(
        read_all(vfs, &at(&container, "docs/zażółć.txt")).unwrap(),
        b"unicode name\n"
    );
    assert_eq!(
        read_all(vfs, &at(&container, "readme.txt")).unwrap(),
        b"hello rar\n"
    );
}

#[test]
fn lists_and_reads_rar4_and_rar5_with_either_tool() {
    let mut ran = 0;
    for tools in [&["7z"][..], &["unrar"][..], &["7z", "unrar"][..]] {
        let Some((_dir, vfs)) = with_tools(tools) else {
            eprintln!("skipping {tools:?}: not installed");
            continue;
        };
        for archive in ["rar4.rar", "rar5.rar"] {
            check_browse(&vfs, archive);
            ran += 1;
        }
    }
    assert!(ran >= 2, "no RAR tool available at all");
}

#[test]
fn magic_bytes_win_over_the_extension() {
    let Some((dir, vfs)) = with_tools(&["7z"]) else {
        return;
    };
    let renamed = dir.path().join("no-extension");
    fs::copy(fixture("rar5.rar"), &renamed).unwrap();
    let root = list(&vfs, &at(&Location::local(&renamed), "")).unwrap();
    assert!(names(&root).contains(&"readme.txt".to_owned()));
    assert!(rar::is_rar_file(&renamed));
    let not_rar = dir.path().join("fake.rar");
    fs::write(&not_rar, b"PK\x03\x04 not really").unwrap();
    assert!(!rar::is_rar_file(&not_rar));
}

#[test]
fn members_seek_and_a_zip_inside_a_rar_is_browsable() {
    let Some((_dir, vfs)) = with_tools(&["7z"]) else {
        return;
    };
    let container = Location::local(fixture("rar5.rar"));
    let mut reader = vfs.open_read(&at(&container, "docs/guide.txt")).unwrap();
    reader.seek(SeekFrom::Start(6)).unwrap();
    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "text\n");
    reader.seek(SeekFrom::Start(0)).unwrap();
    let mut head = [0u8; 5];
    reader.read_exact(&mut head).unwrap();
    assert_eq!(&head, b"guide");

    let zip = at(&container, "inner.zip");
    let inside = list(&vfs, &at(&zip, "")).unwrap();
    assert_eq!(names(&inside), ["inside.txt"]);
    assert_eq!(
        read_all(&vfs, &at(&zip, "inside.txt")).unwrap(),
        b"inside the zip\n"
    );
}

#[test]
fn preview_streams_a_bounded_prefix_and_stops_the_tool() {
    let Some((_dir, vfs)) = with_tools(&["7z"]) else {
        return;
    };
    let container = Location::local(fixture("rar4.rar"));
    let mut reader = vfs.open_read(&at(&container, "docs/guide.txt")).unwrap();
    let mut prefix = [0u8; 4];
    reader.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"guid");
    drop(reader); // killing the tool must not hang or panic
}

/// The password problem of a failed read.
fn password_problem(vfs: &ArchiveVfs, location: &Location) -> Option<lcmd_vfs::PasswordError> {
    let error = match vfs.open_read(location) {
        Ok(mut reader) => {
            let mut out = Vec::new();
            VfsError::from_io(location, reader.read_to_end(&mut out).unwrap_err())
        }
        Err(error) => error,
    };
    error.password().cloned()
}

#[test]
fn encrypted_members_need_a_password_and_a_wrong_one_is_reported() {
    // The fixtures carry random bytes instead of encrypted data, so 7-Zip refuses
    // every password: the wrong-password path with the real tool.
    for archive in ["rar4-encrypted.rar", "rar5-encrypted.rar"] {
        let Some((_dir, vfs)) = with_tools(&["7z", "unrar"]) else {
            return;
        };
        let container = Location::local(fixture(archive));
        let root = list(&vfs, &at(&container, "")).unwrap();
        assert_eq!(names(&root), ["plain.txt", "secret.txt"], "{archive}");
        assert_eq!(
            read_all(&vfs, &at(&container, "plain.txt")).unwrap(),
            b"plain\n"
        );
        let secret = at(&container, "secret.txt");
        assert_eq!(vfs.needs_password(&secret), Some(container.clone()));
        let problem = password_problem(&vfs, &secret).expect(archive);
        assert_eq!(problem, lcmd_vfs::PasswordError::required(&container));
        vfs.remember_password(&container, lcmd_vfs::secret::Password::new("hunter2-rar"));
        assert_eq!(vfs.needs_password(&secret), None);
        let problem = password_problem(&vfs, &secret).expect(archive);
        assert_eq!(problem, lcmd_vfs::PasswordError::wrong(&container));
        assert!(!problem.to_string().contains("hunter2"));
        let error = vfs
            .check_password(
                &container,
                &lcmd_vfs::secret::Password::new("hunter2-rar"),
                &CancelToken::default(),
            )
            .unwrap_err();
        assert_eq!(error.password(), Some(&problem), "{archive}: {error}");
    }
}

#[test]
fn unrar_alone_never_gets_a_password() {
    let Some((_dir, vfs)) = with_tools(&["unrar"]) else {
        return;
    };
    let container = Location::local(fixture("rar5-encrypted.rar"));
    assert_eq!(
        names(&list(&vfs, &at(&container, "")).unwrap()),
        ["plain.txt", "secret.txt"]
    );
    vfs.remember_password(&container, lcmd_vfs::secret::Password::new("hunter2-rar"));
    let error = read_all(&vfs, &at(&container, "secret.txt")).unwrap_err();
    assert!(error.contains("needs 7-Zip"), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
}

/// A stand-in `7z` for RAR members: it extracts `secret.txt` (the fixture's
/// plaintext, 0..16) only for the password `open sesame` read from its standard
/// input, logs its arguments, environment and standard input, and fails like 7-Zip
/// for any other password. Everything else goes to the real 7-Zip.
fn password_checking_7z(dir: &Path) -> PathBuf {
    let real = rar::detect_tools(None)
        .into_iter()
        .find(|tool| tool.path.file_name().is_some_and(|name| name == "7z"))
        .unwrap()
        .path;
    let log = dir.join("log");
    fs::create_dir_all(&log).unwrap();
    fake_tool(
        &dir.join("7z"),
        &format!(
            r#"#!/bin/sh
log='{log}'
printf '%s\n' "$@" >> "$log/argv"
env >> "$log/env"
case "$1" in
  e|x|t) ;;
  *) exec '{real}' "$@" ;;
esac
for argument in "$@"; do
  [ "$argument" = "-p" ] && exec '{real}' "$@"
  case "$argument" in -p*) echo "password in argv" >&2; exit 9 ;; esac
done
IFS= read -r password
printf '%s\n' "$password" >> "$log/stdin"
if [ "$password" = "open sesame" ]; then
  printf '\000\001\002\003\004\005\006\007\010\011\012\013\014\015\016\017'
  exit 0
fi
echo "ERROR: Data Error in encrypted file. Wrong password? : secret.txt" >&2
exit 2
"#,
            log = log.display(),
            real = real.display(),
        ),
    );
    log
}

#[test]
fn rar_passwords_reach_7z_on_standard_input_only() {
    let Some(_) = tool_dir(&["7z"]) else {
        return;
    };
    let dir = scratch();
    let log = password_checking_7z(dir.path());
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    for archive in ["rar4-encrypted.rar", "rar5-encrypted.rar"] {
        let container = Location::local(fixture(archive));
        let secret = at(&container, "secret.txt");
        assert_eq!(names(&list(&vfs, &at(&container, "")).unwrap()).len(), 2);
        // Wrong, then right.
        let wrong = lcmd_vfs::secret::Password::new("not it");
        let error = vfs
            .check_password(&container, &wrong, &CancelToken::default())
            .unwrap_err();
        assert_eq!(
            error.password(),
            Some(&lcmd_vfs::PasswordError::wrong(&container)),
            "{archive}: {error}"
        );
        assert!(!vfs.has_password(&container));
        let right = lcmd_vfs::secret::Password::new("open sesame");
        vfs.check_password(&container, &right, &CancelToken::default())
            .unwrap();
        assert!(vfs.has_password(&container));
        assert_eq!(
            read_all(&vfs, &secret).unwrap(),
            (0_u8..16).collect::<Vec<_>>()
        );
    }
    let stdin = fs::read_to_string(log.join("stdin")).unwrap();
    assert!(stdin.lines().any(|line| line == "open sesame"), "{stdin}");
    assert!(stdin.lines().any(|line| line == "not it"), "{stdin}");
    for file in ["argv", "env"] {
        let text = fs::read_to_string(log.join(file)).unwrap();
        assert!(!text.contains("open sesame"), "password in {file}: {text}");
        assert!(!text.contains("not it"), "password in {file}: {text}");
    }
}

#[test]
fn traversal_names_are_made_safe_and_bombs_rejected() {
    let Some((_dir, vfs)) = with_tools(&["7z", "unrar"]) else {
        return;
    };
    // Traversal and absolute names are listed under safe names
    // (`member_names`): nothing named `..`, the evil file inside the archive.
    for archive in ["rar4-traversal.rar", "rar5-traversal.rar"] {
        let container = Location::local(fixture(archive));
        let mut found = Vec::new();
        let mut pending = vec![String::new()];
        while let Some(folder) = pending.pop() {
            for entry in list(&vfs, &at(&container, &folder)).unwrap() {
                let name = entry.name.to_string_lossy().into_owned();
                assert!(
                    name != ".." && name != "." && !name.contains('/'),
                    "{archive}: {name}"
                );
                let path = if folder.is_empty() {
                    name
                } else {
                    format!("{folder}/{name}")
                };
                if entry.kind == lcmd_vfs::EntryKind::Dir {
                    pending.push(path.clone());
                }
                found.push(path);
            }
        }
        assert!(found.contains(&"ok.txt".to_owned()), "{archive}: {found:?}");
        assert!(
            found.iter().any(|path| path.ends_with("evil.txt")),
            "{archive}: {found:?}"
        );
    }
    let container = Location::local(fixture("rar5-bomb.rar"));
    let error = list(&vfs, &at(&container, "")).unwrap_err().to_string();
    assert!(error.contains("limit exceeded"), "{error}");
}

#[test]
fn all_write_operations_are_refused_as_read_only() {
    let Some((_dir, vfs)) = with_tools(&["7z"]) else {
        return;
    };
    let container = Location::local(fixture("rar5.rar"));
    let member = at(&container, "docs/guide.txt");
    let folder = at(&container, "docs");
    let refused = |result: Result<(), VfsError>| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("read-only"), "{error}");
    };
    refused(vfs.open_write(&member, WriteOpts).map(|_| ()));
    refused(vfs.create_dir(&at(&container, "new")));
    refused(vfs.remove(&member, false));
    refused(vfs.remove(&folder, true));
    refused(vfs.rename(&member, &at(&container, "docs/other.txt")));
    // The archive itself is untouched.
    assert_eq!(fs::read(fixture("rar5.rar")).unwrap().len(), 458);
}

#[test]
fn a_missing_tool_gives_a_clear_message() {
    let empty = scratch();
    let vfs = ArchiveVfs::default().with_rar_search_path(empty.path());
    let container = Location::local(fixture("rar5.rar"));
    let error = list(&vfs, &at(&container, "")).unwrap_err().to_string();
    assert!(
        error.contains("RAR support needs unrar or 7-Zip installed"),
        "{error}"
    );
}

/// Debian's `unrar-free` 0.3.1, which `apt install unrar-free` makes `/usr/bin/unrar`: the
/// output captured from it in a `debian:13` container. Its listing (of `rar5.rar`) has no
/// line that the parser of `unrar vt` knows.
const UNRAR_FREE: &str = r"#!/bin/sh
if [ $# = 1 ] && [ $1 = --version ]; then
  echo 'unrar-free 0.3.1'
  exit 0
fi
cat <<'END'
archive name is '/fx/rar5.rar'
trying to open multivolume archive
destination directory is '/fx'
mode = 2
force = 0
extract_newer = 0
junk_paths = 0

unrar-free 0.3.1  Copyright (C) 2004  Ben Asselstine, Jeroen Dekkers

given a list of 0 files.

RAR archive /fx/rar5.rar

Pathname/Comment
                  Size   Date   Time     Attr
----------------------------------------------
 inside.txt
                    15 07-12-26 22:42   .....A
----------------------------------------------
    1               15
END
";

#[test]
fn unrar_free_alone_is_no_rar_tool() {
    let dir = scratch();
    fake_tool(&dir.path().join("unrar"), UNRAR_FREE);
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    let container = Location::local(fixture("rar5.rar"));
    let error = list(&vfs, &at(&container, "")).unwrap_err().to_string();
    assert!(
        error.contains("RAR support needs unrar or 7-Zip installed"),
        "{error}"
    );
    assert_eq!(rar::detect_tools(Some(dir.path().as_os_str())).len(), 0);
}

#[test]
fn unrar_free_leaves_rar_archives_to_7zip() {
    let Some((dir, vfs)) = with_tools(&["7z"]) else {
        return;
    };
    fake_tool(&dir.path().join("unrar"), UNRAR_FREE);
    let tools = rar::detect_tools(Some(dir.path().as_os_str()));
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].kind, rar::ToolKind::SevenZip);
    check_browse(&vfs, "rar5.rar");
}

#[test]
fn a_listing_that_is_not_understood_is_no_empty_folder() {
    for (name, script) in [
        (
            "unrar",
            "#!/bin/sh\necho 'some other program 1.0'\necho ' a.txt'\n",
        ),
        (
            "7z",
            "#!/bin/sh\necho 'some other program 1.0'\necho ' a.txt'\n",
        ),
    ] {
        let dir = scratch();
        fake_tool(&dir.path().join(name), script);
        let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
        let container = Location::local(fixture("rar5.rar"));
        let error = list(&vfs, &at(&container, "")).unwrap_err().to_string();
        assert!(
            error.contains(rar::UNKNOWN_LISTING_MESSAGE),
            "{name}: {error}"
        );
    }
}

/// Empty RAR 4 and RAR 5 archives: signature, main header and end header.
const EMPTY_ARCHIVES: [(&str, &[u8]); 2] = [
    (
        "empty4.rar",
        b"Rar!\x1a\x07\x00\xcf\x90\x73\x00\x00\x0d\x00\x00\x00\x00\x00\x00\x00\xc4\x3d\x7b\x00\x40\x07\x00",
    ),
    (
        "empty5.rar",
        b"Rar!\x1a\x07\x01\x00\xc5\x1a\x33\x32\x03\x01\x00\x00\x19\xb2\x3a\x35\x03\x05\x00\x00",
    ),
];

#[test]
fn an_empty_rar_archive_opens_as_an_empty_folder() {
    let archives = scratch();
    // With 7-Zip, and with `unrar` 7.12 (Debian 13), whose output for them the script
    // prints. (`unrar` 7.30 looks for a next volume of an archive without files and fails.)
    let unrar = scratch();
    fake_tool(
        &unrar.path().join("unrar"),
        "#!/bin/sh\n[ $1 = --version ] && exit 7\nprintf '\\nUNRAR 7.12 freeware\\n\\nArchive: a.rar\\nDetails: RAR 5\\n\\n'\n",
    );
    let seven = with_tools(&["7z"]);
    let mut all = vec![ArchiveVfs::default().with_rar_search_path(unrar.path())];
    all.extend(
        seven
            .as_ref()
            .map(|(dir, _)| ArchiveVfs::default().with_rar_search_path(dir.path())),
    );
    for vfs in &all {
        for (name, bytes) in EMPTY_ARCHIVES {
            let path = archives.path().join(name);
            fs::write(&path, bytes).unwrap();
            let entries = list(vfs, &at(&Location::local(path), ""))
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(entries.is_empty(), "{name}");
        }
    }
}

#[test]
fn a_broken_first_tool_falls_back_to_the_next() {
    let dir = scratch();
    let fake = dir.path().join("7z");
    fake_tool(
        &fake,
        "#!/bin/sh\necho 'ERROR: Cannot open the file as archive' >&2\nexit 2\n",
    );
    let Some(real) = rar::detect_tools(None)
        .into_iter()
        .find(|t| t.kind == rar::ToolKind::Unrar)
    else {
        return;
    };
    std::os::unix::fs::symlink(real.path, dir.path().join("unrar")).unwrap();
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    check_browse(&vfs, "rar5.rar");
}

#[test]
fn entry_and_size_limits_apply_to_rar() {
    let Some((_dir, _)) = with_tools(&["7z"]) else {
        return;
    };
    let dir = tool_dir(&["7z"]).unwrap();
    let config = ArchivesConfig {
        max_entries: 3,
        ..ArchivesConfig::default()
    };
    let vfs = ArchiveVfs::new(config).with_rar_search_path(dir.path());
    let error = list(&vfs, &at(&Location::local(fixture("rar5.rar")), ""))
        .unwrap_err()
        .to_string();
    assert!(error.contains("limit"), "{error}");
}

fn process_gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn cancelling_a_read_kills_the_tool_process() {
    let dir = scratch();
    let pid_file = dir.path().join("pid");
    let fake = dir.path().join("7z");
    // `l` lists one 10-byte member; `e` records its pid, emits some bytes and then hangs.
    fake_tool(
        &fake,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n l) printf -- '----------\\nPath = big.bin\\nFolder = -\\nSize = 10\\n';;\n e) echo $$ > '{}'; printf abc; exec sleep 60;;\nesac\n",
            pid_file.display()
        ),
    );
    let archive = dir.path().join("a.rar");
    fs::copy(fixture("rar5.rar"), &archive).unwrap();
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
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
    assert!(
        process_gone(pid),
        "the tool process must be gone after cancel"
    );
}

#[test]
fn dropping_a_reader_kills_the_tool_process() {
    let dir = scratch();
    let pid_file = dir.path().join("pid");
    let fake = dir.path().join("7z");
    fake_tool(
        &fake,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n l) printf -- '----------\\nPath = big.bin\\nFolder = -\\nSize = 10\\n';;\n e) echo $$ > '{}'; printf abc; exec sleep 60;;\nesac\n",
            pid_file.display()
        ),
    );
    let archive = dir.path().join("a.rar");
    fs::copy(fixture("rar5.rar"), &archive).unwrap();
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    let mut reader = vfs
        .open_read(&at(&Location::local(&archive), "big.bin"))
        .unwrap();
    let mut first = [0u8; 3];
    reader.read_exact(&mut first).unwrap();
    let pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    drop(reader);
    assert!(process_gone(pid));
}

#[test]
fn a_failing_tool_is_an_error_even_after_all_bytes_arrived() {
    let dir = scratch();
    let fake = dir.path().join("7z");
    fake_tool(
        &fake,
        "#!/bin/sh\ncase \"$1\" in\n l) printf -- '----------\\nPath = f\\nFolder = -\\nSize = 3\\n';;\n e) printf abc; echo 'ERROR: CRC Failed : f' >&2; exit 2;;\nesac\n",
    );
    let archive = dir.path().join("a.rar");
    fs::copy(fixture("rar5.rar"), &archive).unwrap();
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    let error = read_all(&vfs, &at(&Location::local(&archive), "f")).unwrap_err();
    assert!(error.contains("CRC Failed"), "{error}");
}

#[test]
fn extract_all_commands_work_for_both_tools() {
    for kind in [rar::ToolKind::SevenZip, rar::ToolKind::Unrar] {
        let Some(tool) = rar::detect_tools(None).into_iter().find(|t| t.kind == kind) else {
            continue;
        };
        for archive in ["rar4.rar", "rar5.rar"] {
            let out = scratch();
            let status = rar::extract_all_command(&tool, &fixture(archive), out.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "{kind:?} {archive}");
            assert_eq!(
                fs::read(out.path().join("docs/deep/nested.txt")).unwrap(),
                b"nested file\n"
            );
        }
    }
}

/// Reads every file of `archive` in one pass, and each alone.
fn check_pass(tool: &str, archive: &str) {
    let Some(real) = tool_dir(&[tool]) else {
        return;
    };
    let tools = scratch();
    let runs = tools.path().join("runs");
    fake_tool(
        &tools.path().join(tool),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\nexec '{}' \"$@\"\n",
            runs.display(),
            real.path().join(tool).display()
        ),
    );
    let vfs = ArchiveVfs::default().with_rar_search_path(tools.path());
    let container = Location::local(fixture(archive));
    let mut files = Vec::new();
    let mut folders = vec![at(&container, "")];
    while let Some(folder) = folders.pop() {
        for entry in list(&vfs, &folder).unwrap() {
            if entry.is_dir() {
                folders.push(entry.location);
            } else if let Location::Archive { inner, .. } = &entry.location {
                files.push((inner.0.clone(), entry.location.clone()));
            }
        }
    }
    assert!(files.len() > 1, "{archive}");
    let cancel = CancelToken::default();
    let pass = vfs
        .start_pass(
            &container,
            files.iter().map(|(inner, _)| inner.as_path()),
            &cancel,
        )
        .unwrap_or_else(|| panic!("no pass over {archive}"));
    files.sort_by_key(|(inner, _)| pass.place(inner));
    fs::write(&runs, "").unwrap();
    let together: Vec<Vec<u8>> = files
        .iter()
        .map(|(inner, location)| {
            let mut data = Vec::new();
            vfs.open_read_with_cancel(location, &cancel)
                .unwrap()
                .read_to_end(&mut data)
                .unwrap_or_else(|error| panic!("{tool} {archive} {}: {error}", inner.display()));
            data
        })
        .collect();
    let ran = fs::read_to_string(&runs).unwrap();
    assert_eq!(ran.lines().count(), 1, "{tool} {archive}: {ran}");
    drop(pass);
    for ((_, location), data) in files.iter().zip(&together) {
        assert!(read_all(&vfs, location).unwrap() == *data, "{archive}");
    }
}

#[test]
fn all_files_come_from_one_run_of_either_tool() {
    for tool in ["7z", "unrar"] {
        for archive in ["rar4.rar", "rar5.rar", "vol5.part1.rar"] {
            check_pass(tool, archive);
        }
    }
    // Packed, so 7-Zip needs a RAR decoder, which not every build has.
    for archive in ["dos-solid.rar", "dos-plain.rar"] {
        check_pass("unrar", archive);
    }
}

/// A job reads in an order of its own: the files of a solid archive still come
/// from one run of the tool.
#[test]
fn a_solid_archive_gives_files_in_any_order_from_one_run() {
    let Some(real) = tool_dir(&["unrar"]) else {
        return;
    };
    let tools = scratch();
    let runs = tools.path().join("runs");
    fake_tool(
        &tools.path().join("unrar"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\nexec '{}' \"$@\"\n",
            runs.display(),
            real.path().join("unrar").display()
        ),
    );
    let vfs = ArchiveVfs::default().with_rar_search_path(tools.path());
    for archive in ["dos-solid.rar", "dos-plain.rar"] {
        let container = Location::local(fixture(archive));
        let mut files = Vec::new();
        let mut folders = vec![at(&container, "")];
        while let Some(folder) = folders.pop() {
            for entry in list(&vfs, &folder).unwrap() {
                if entry.is_dir() {
                    folders.push(entry.location);
                } else {
                    files.push(entry.location);
                }
            }
        }
        let cancel = CancelToken::default();
        let pass = vfs.start_pass_for(&files, &cancel);
        // Nothing to gain where each file is packed on its own.
        assert_eq!(pass.is_some(), archive == "dos-solid.rar", "{archive}");
        if pass.is_none() {
            continue;
        }
        files.reverse();
        fs::write(&runs, "").unwrap();
        let contents = |location: &Location| {
            let mut data = Vec::new();
            vfs.open_read_with_cancel(location, &cancel)
                .unwrap()
                .read_to_end(&mut data)
                .unwrap();
            data
        };
        // Twice: a job that verifies reads a file again.
        let together: Vec<_> = files
            .iter()
            .map(|file| (contents(file), contents(file)))
            .collect();
        assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
        drop(pass);
        for (file, (first, second)) in files.iter().zip(together) {
            let alone = read_all(&vfs, file).unwrap();
            assert!(first == alone && second == alone, "{file}");
        }
    }
}

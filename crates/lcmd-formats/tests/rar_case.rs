//! RAR members whose names a tool takes for one another: names that differ only in case, and
//! more, for `unrar` for Windows (see the module documentation of `lcmd_formats::rar`). Each
//! member gives its own bytes or a refusal, never another member's bytes.
//!
//! Runs with the tools installed: on Windows also with the `UnRAR.exe` of `WinRAR` in its default
//! folder. Without a tool, its part is skipped with a message.
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::rar::{self, RarTool, Selection, ToolKind};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Location, Vfs};

/// The members of `rar4-twins.rar` and `rar5-twins.rar` (`gen_fixtures.py`, `twins`), and
/// whether `unrar` for Windows may be unable to read them: the first of two with one size is printed for
/// both (`same/b.txt`, `n/straße`), and `e/in` before `E`, of the same size.
const TWINS: &[(&str, &str, bool)] = &[
    ("a.txt", "lower\n", false),
    ("A.txt", "UPPER!!\n", false),
    ("Dir/x", "Dir x\n", false),
    ("dir/x", "dir x, longer\n", false),
    ("same/b.txt", "first\n", false),
    ("same/B.txt", "SECOND", true),
    ("c/in", "in c\n", false),
    ("C", "file C, longer\n", false),
    ("e/in", "in e\n", false),
    ("E", "FILE\n", true),
    ("n/straße", "sharp s 1", false),
    ("n/strasse", "double s2", true),
    ("n/\u{e9}", "composed", false),
    ("n/e\u{301}", "decomposed", false),
    ("n/zero", "", false),
    ("n/ZERO", "not empty\n", false),
    ("single.txt", "only one\n", false),
];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/rar")
        .join(name)
}

/// The installed tool of `kind`, also where `WinRAR`'s installer puts `UnRAR.exe`.
fn tool(kind: ToolKind) -> Option<RarTool> {
    let mut found = rar::detect_tools(None);
    if let Some(programs) = std::env::var_os("ProgramFiles") {
        let folder: OsString = Path::new(&programs).join("WinRAR").into();
        found.extend(rar::detect_tools(Some(&folder)));
    }
    let tool = found.into_iter().find(|tool| tool.kind == kind);
    if tool.is_none() {
        eprintln!("skipped: no {kind:?} for RAR archives is installed");
    }
    tool
}

/// A file system that finds only `tool`, and the folder it finds it in (a link to the program,
/// or on Windows a copy).
fn only(tool: &RarTool) -> (tempfile::TempDir, ArchiveVfs) {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join(tool.path.file_name().unwrap());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&tool.path, target).unwrap();
    #[cfg(windows)]
    {
        std::fs::copy(&tool.path, target).unwrap();
        // The program 7-Zip needs next to it.
        let library = tool.path.with_file_name("7z.dll");
        if tool.kind == ToolKind::SevenZip && library.exists() {
            std::fs::copy(library, dir.path().join("7z.dll")).unwrap();
        }
    }
    let vfs = ArchiveVfs::default().with_rar_search_path(dir.path());
    (dir, vfs)
}

fn read(vfs: &ArchiveVfs, archive: &Path, inner: &str) -> Result<Vec<u8>, String> {
    let location = Location::Archive {
        container: Box::new(Location::local(archive)),
        inner: ArchivePath(inner.into()),
    };
    let mut out = Vec::new();
    vfs.open_read(&location)
        .map_err(|error| error.to_string())?
        .read_to_end(&mut out)
        .map_err(|error| error.to_string())?;
    Ok(out)
}

#[test]
fn members_with_names_a_tool_takes_for_one_give_their_own_bytes_or_an_error() {
    for kind in [ToolKind::Unrar, ToolKind::SevenZip] {
        let Some(tool) = tool(kind) else { continue };
        let (_dir, vfs) = only(&tool);
        for archive in ["rar4-twins.rar", "rar5-twins.rar"] {
            for &(name, content, refused) in TWINS {
                let result = read(&vfs, &fixture(archive), name);
                let windows_unrar = cfg!(windows) && kind == ToolKind::Unrar;
                match result {
                    Err(error) if refused && windows_unrar => assert!(
                        error.contains(rar::UNRAR_CASE_MESSAGE),
                        "{kind:?} {archive} {name}: {error}"
                    ),
                    result => {
                        assert_eq!(
                            result.as_deref(),
                            Ok(content.as_bytes()),
                            "{kind:?} {archive} {name}"
                        );
                        // `unrar` finds `straße` for `strasse` only sometimes, but the
                        // other case always.
                        assert!(
                            !(refused && windows_unrar) || name == "n/strasse",
                            "{archive} {name} was read"
                        );
                    }
                }
            }
        }
        // Made by WinRAR itself.
        let real = fixture("case-twins.rar");
        assert_eq!(read(&vfs, &real, "a.txt").as_deref(), Ok(&b"lower"[..]));
        assert_eq!(read(&vfs, &real, "A.txt").as_deref(), Ok(&b"UPPER!"[..]));
    }
}

/// The size switches and the check work with the real `unrar` of this system.
#[test]
fn unrar_reads_a_member_by_size_and_checks_it() {
    let Some(tool) = tool(ToolKind::Unrar) else {
        return;
    };
    let archive = fixture("rar5-twins.rar");
    let open = |name: &str, size: u64, selection| -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        rar::open_member(
            &tool,
            &archive,
            (name.as_bytes(), size),
            selection,
            &CancelToken::default(),
            None,
        )
        .map_err(|error| error.to_string())?
        .read_to_end(&mut out)
        .map_err(|error| error.to_string())?;
        Ok(out)
    };
    let crc32 = crc32fast::hash(b"lower\n");
    for selection in [
        Selection::ByName,
        Selection::BySize { crc32: None },
        Selection::BySize { crc32: Some(crc32) },
        Selection::Checked { crc32 },
    ] {
        assert_eq!(open("a.txt", 6, selection).unwrap(), b"lower\n");
    }
    // No member of that name has this size.
    assert!(open("a.txt", 7, Selection::BySize { crc32: None }).is_err());
    let other = crc32 ^ 1;
    for selection in [
        Selection::BySize { crc32: Some(other) },
        Selection::Checked { crc32: other },
        Selection::Refused,
    ] {
        let error = open("a.txt", 6, selection).unwrap_err();
        assert!(error.contains(rar::UNRAR_CASE_MESSAGE), "{error}");
    }
}

/// More data than is checked in memory: read twice, and of another member with this size nothing
/// is handed out. The tool is a script that prints the same data for every name, as `unrar` for
/// Windows does for twins.
#[cfg(unix)]
#[test]
fn a_large_member_is_checked_before_its_data_is_handed_out() {
    use std::os::unix::fs::PermissionsExt;
    const SIZE: usize = 9 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unrar");
    let runs = dir.path().join("runs");
    // Written by a child process: see `fake_tool` in `rar.rs`.
    let script = format!(
        "#!/bin/sh\necho run >> '{}'\nhead -c {SIZE} /dev/zero\n",
        runs.display()
    );
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$2" > "$1""#, "sh"])
        .arg(&path)
        .arg(script)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tool = RarTool {
        kind: ToolKind::Unrar,
        path,
    };
    let open = |crc32| {
        rar::open_member(
            &tool,
            Path::new("a.rar"),
            (b"big", SIZE as u64),
            Selection::Checked { crc32 },
            &CancelToken::default(),
            None,
        )
    };
    let count = || std::fs::read_to_string(&runs).unwrap().lines().count();
    let zeros = vec![0_u8; SIZE];
    let mut out = Vec::new();
    open(crc32fast::hash(&zeros))
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    assert!(out == zeros);
    assert_eq!(count(), 2);
    let error = open(1).err().expect("another member's data");
    assert!(error.to_string().contains(rar::UNRAR_CASE_MESSAGE));
    assert_eq!(count(), 3);
}

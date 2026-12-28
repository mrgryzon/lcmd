//! Symbolic links of archives work once unpacked: on Windows they are written
//! with `\` and as links to a folder where they lead to one, also through a link
//! made later, and a link is left out whose target leads out of the destination in
//! any spelling Windows would follow.
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::Unpack;
use super::conflicts::tests::Item::{self, File, Link};
use super::conflicts::tests::{Format, make};
use super::tests::{await_job, have, manager, tar_with};
use crate::jobs::{ConflictPolicy, Outcome};

/// The links come before what they lead to, and before the links they go
/// through.
const TREE: &[Item] = &[
    Link("chain", "b"),
    Link("through", "a/first/sub"),
    Link("a/first", "second"),
    Link("a/second", "../b"),
    Link("a/link", "../b/file"),
    Link("a/folder", "../b"),
    Link("a/nothing", "../b/none"),
    File("b/file", "data"),
    File("b/sub/deep", "deep"),
];

/// The same tree packed on Linux by `7z a -snl`, with 2020-01-01 as the time
/// of every member.
const LINUX_7Z: &str = "\
    377abcaf271c0004282ecaf803010000000000002200000000000000c9e998d6e00033002d5d0039994891b169\
    9664d42ebcf9f9ab2941b5f4f0c61921949bdfe8665c25bf7a65e9939e3ab082a33e36a8e02100000000813307\
    ae0fd14c80a8a090a0775ec540188e4644ab762ad8986bd8b41b52eb92b2a78fd20e543c32ae4bf9e69b350991\
    873af95381c47109208199bfbaa31b1fea096f0b28e3121555198d05ba34afc13ba5c378b1c2e2487e8a8b3374\
    1afd73f4b1cb63a26a74a1abfb169d081b72504e9302c676e23f8c68a1472afc2f795738491f3e4dfbd98ff108\
    2db747974c9617027dcbd28a741b5dea81546134611214bf7e46a5a79f8c966b676fdc45d2b7eb561d9d313772\
    03a712651a623e38f2d517446218cc3bc530cd0000170635010980ce00070b01000123030101055d001000000c\
    81a60a013784c7530000";

fn linux_7z(root: &Path) -> PathBuf {
    let bytes: Vec<u8> = (0..LINUX_7Z.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&LINUX_7Z[at..at + 2], 16).unwrap())
        .collect();
    let archive = root.join("linux.7z");
    fs::write(&archive, bytes).unwrap();
    archive
}

/// Whether this user may not create symbolic links (Windows without
/// administrator rights or developer mode).
fn links_missing(root: &Path) -> bool {
    let probe = root.join("probe");
    let missing = super::make_symlink(Path::new("x"), &probe).is_err();
    if missing {
        eprintln!("skipped: this user may not create symbolic links");
    } else {
        fs::remove_file(probe).unwrap();
    }
    missing
}

fn assert_tree_works(out: &Path, format: &str) {
    for item in TREE {
        let Link(name, target) = *item else { continue };
        let path = out.join(name);
        // Compared as text: a path of Windows equals one with other separators.
        assert_eq!(
            fs::read_link(&path).unwrap().to_str().unwrap(),
            target.replace('/', std::path::MAIN_SEPARATOR_STR),
            "{format}: {name}"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            let kind = fs::symlink_metadata(&path).unwrap().file_type();
            assert_eq!(
                kind.is_symlink_dir(),
                !matches!(name, "a/link" | "a/nothing"),
                "{format}: {name}"
            );
        }
    }
    let read = |name: &str| {
        fs::read_to_string(out.join(name))
            .unwrap_or_else(|error| panic!("{format}: {name}: {error}"))
    };
    for file in [
        "a/link",
        "a/folder/file",
        "a/first/file",
        "a/second/file",
        "chain/file",
    ] {
        assert_eq!(read(file), "data", "{format}: {file}");
    }
    assert_eq!(read("through/deep"), "deep", "{format}");
    for folder in ["a/folder", "a/first", "a/second", "chain", "through"] {
        assert!(
            fs::read_dir(out.join(folder)).unwrap().count() > 0,
            "{format}: {folder}"
        );
    }
    assert!(fs::metadata(out.join("a/nothing")).is_err(), "{format}");
}

fn modified(path: &Path) -> SystemTime {
    fs::symlink_metadata(path).unwrap().modified().unwrap()
}

#[test]
fn links_of_every_format_open_after_unpacking() {
    let root = tempfile::tempdir().unwrap();
    if links_missing(root.path()) {
        return;
    }
    for format in [Format::Zip, Format::Tar, Format::Iso] {
        let archive = make(root.path(), format, TREE).unwrap();
        let out = root.path().join(format!("{format:?} out"));
        assert_eq!(
            await_job(&manager(), Unpack::new(&archive, &out)),
            Outcome::Ok,
            "{format:?}"
        );
        assert_tree_works(&out, &format!("{format:?}"));
        // Again over the links to folders, and files over them.
        let mut again = Unpack::new(&archive, &out);
        again.conflict_policy = ConflictPolicy::Overwrite;
        assert_eq!(
            await_job(&manager(), again),
            Outcome::Ok,
            "{format:?} again"
        );
        assert_tree_works(&out, &format!("{format:?} again"));
        if format == Format::Tar {
            // Also of a link that was made again as one to a folder.
            for link in ["a/link", "a/first", "through"] {
                assert_eq!(
                    modified(&out.join(link)),
                    UNIX_EPOCH + Duration::from_secs(1_000_000_000),
                    "{link}"
                );
            }
        }
    }
}

#[test]
fn links_of_a_7z_made_on_linux_open_after_unpacking() {
    let root = tempfile::tempdir().unwrap();
    if !have("7z") || links_missing(root.path()) {
        eprintln!("skipped: no 7z or no symbolic links");
        return;
    }
    let archive = linux_7z(root.path());
    let out = root.path().join("out");
    assert_eq!(
        await_job(&manager(), Unpack::new(&archive, &out)),
        Outcome::Ok
    );
    assert_tree_works(&out, "7z");
    // 7-Zip lists local times, which tests on Windows read as UTC (they install
    // no offset): there the links made again are compared with one that was not.
    let time = if cfg!(windows) {
        modified(&out.join("a/link"))
    } else {
        UNIX_EPOCH + Duration::from_hours(438_288)
    };
    for link in ["a/link", "a/first", "through"] {
        assert_eq!(modified(&out.join(link)), time, "{link}");
    }
}

/// In a 7z packed on Windows 7-Zip makes the link itself, in the staging folder.
#[cfg(windows)]
#[test]
fn a_link_of_a_7z_made_on_windows_opens_after_unpacking() {
    let root = tempfile::tempdir().unwrap();
    if links_missing(root.path()) {
        return;
    }
    let items = &[Link("chain", "b"), File("b/file", "data")];
    let Some(archive) = make(root.path(), Format::SevenZip, items) else {
        return;
    };
    let out = root.path().join("out");
    assert_eq!(
        await_job(&manager(), Unpack::new(&archive, &out)),
        Outcome::Ok
    );
    assert_eq!(fs::read_link(out.join("chain")).unwrap(), Path::new("b"));
    assert_eq!(fs::read_to_string(out.join("chain/file")).unwrap(), "data");
}

/// A link to a folder that is in the way of a file is replaced, and what it
/// leads to stays.
#[test]
fn a_file_replaces_a_link_to_a_folder() {
    let root = tempfile::tempdir().unwrap();
    if links_missing(root.path()) {
        return;
    }
    let out = root.path().join("out");
    fs::create_dir_all(out.join("folder")).unwrap();
    fs::write(out.join("folder/keep"), "keep").unwrap();
    for format in [Format::Zip, Format::Tar] {
        let _ = fs::remove_file(out.join("name"));
        super::make_symlink(Path::new("folder"), &out.join("name")).unwrap();
        let archive = make(root.path(), format, &[File("name", "file")]).unwrap();
        let mut unpack = Unpack::new(&archive, &out);
        unpack.conflict_policy = ConflictPolicy::Overwrite;
        assert_eq!(await_job(&manager(), unpack), Outcome::Ok, "{format:?}");
        assert!(fs::symlink_metadata(out.join("name")).unwrap().is_file());
        assert_eq!(fs::read_to_string(out.join("name")).unwrap(), "file");
        assert_eq!(fs::read_to_string(out.join("folder/keep")).unwrap(), "keep");
    }
}

fn tar_link(root: &Path, target: &str) -> PathBuf {
    let archive = root.join("link.tar");
    let bytes = tar_with(|builder| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_path("a/link").unwrap();
        header.set_mode(0o777);
        header.set_size(0);
        // As it is: `set_link_name` changes `\` on Windows.
        header.set_link_name_literal(target).unwrap();
        header.set_cksum();
        builder.append(&header, &b""[..]).unwrap();
    });
    fs::write(&archive, bytes).unwrap();
    archive
}

fn zip_link(root: &Path, target: &str) -> PathBuf {
    let archive = root.join("link.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    zip.add_symlink("a/link", target, zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.finish().unwrap();
    archive
}

/// Unpacks `a/link` with `target` from a TAR and a ZIP archive into folders of
/// their own.
fn unpack_link(root: &Path, target: &str) -> Vec<(Outcome, PathBuf)> {
    [tar_link(root, target), zip_link(root, target)]
        .into_iter()
        .map(|archive| {
            let out = tempfile::tempdir_in(root).unwrap().keep();
            (await_job(&manager(), Unpack::new(&archive, &out)), out)
        })
        .collect()
}

#[test]
fn links_absolute_on_windows_are_left_out() {
    let root = tempfile::tempdir().unwrap();
    for target in [
        "/etc",
        "\\etc",
        "C:x",
        "c:/x",
        "C:\\x",
        "//server/share",
        "\\\\server\\share",
        "/\\server/share",
        "//?/C:/x",
        "\\\\?\\C:\\x",
        "\\\\.\\pipe\\x",
        "\\??\\C:\\x",
    ] {
        for (outcome, out) in unpack_link(root.path(), target) {
            assert!(
                matches!(&outcome, Outcome::Partial { links, .. } if links.count() == 1),
                "{target}: {outcome:?}"
            );
            assert!(
                fs::symlink_metadata(out.join("a/link")).is_err(),
                "{target}"
            );
        }
    }
}

/// On Unix `\` is a character of a name; Windows climbs there.
#[cfg(windows)]
#[test]
fn links_that_climb_out_by_backslashes_are_left_out() {
    let root = tempfile::tempdir().unwrap();
    for target in [
        "..\\..",
        "..\\..\\x",
        "..\\../x",
        "../..\\x",
        "b\\..\\..\\..\\x",
        "b\\..",
    ] {
        for (outcome, out) in unpack_link(root.path(), target) {
            assert!(
                matches!(&outcome, Outcome::Partial { links, .. } if links.count() == 1),
                "{target}: {outcome:?}"
            );
            assert!(
                fs::symlink_metadata(out.join("a/link")).is_err(),
                "{target}"
            );
        }
    }
}

/// Names Windows would read as a drive, a named stream or `..` are written as
/// Unpack names a member like that, so such a link leads nowhere else.
#[cfg(windows)]
#[test]
fn links_to_names_windows_reads_otherwise_get_the_name_of_the_member() {
    let root = tempfile::tempdir().unwrap();
    if links_missing(root.path()) {
        return;
    }
    for (target, written) in [
        ("./C:x", "C\u{FF1A}x"),
        ("b/C:/x", "b\\C\u{FF1A}\\x"),
        ("file:stream", "file\u{FF1A}stream"),
        (
            "b/.. /.. /.. /x",
            "b\\..\u{2420}\\..\u{2420}\\..\u{2420}\\x",
        ),
    ] {
        for (outcome, out) in unpack_link(root.path(), target) {
            assert_eq!(outcome, Outcome::Ok, "{target}");
            assert_eq!(
                fs::read_link(out.join("a/link")).unwrap().to_str().unwrap(),
                written,
                "{target}"
            );
        }
    }
}

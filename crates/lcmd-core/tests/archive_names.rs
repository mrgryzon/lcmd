//! Member names that are not safe as stored (absolute, `..`, `:` and `\`,
//! not UTF-8, colliding, too long, with NUL) and links inside archives: the
//! archive opens, every member is shown under a safe name, copying and Unpack
//! write only under the destination, and links are followed inside the
//! archive only. Synthetic archives built here; Unix only (names with bytes
//! that are not UTF-8, FIFOs, links). The Windows mapping of names is tested
//! as a pure function in `member_names_tests.rs`.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::member_names::outside_folder_name;
use lcmd_core::{
    Answer, BasicPlatform, CancelToken, ConflictPolicy, Copy, EntryKind, JobEvent, JobManager,
    JobQuestion, JobState, Location, Operation, Outcome, Unpack, Vfs, VfsRegistry,
};

const MAILDIR: &[u8] = b"./mail/cur/1256386342.M185761P70893.host,S=1574,W=1623:2,ST";
const SHOWN_MAILDIR: &str = "mail/cur/1256386342.M185761P70893.host,S=1574,W=1623:2,ST";

/// A GNU long name (`L`) or long link (`K`) header for the next entry.
fn long(tar: &mut tar::Builder<Vec<u8>>, kind: u8, bytes: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.as_gnu_mut().unwrap().name[..13].copy_from_slice(b"././@LongLink");
    header.set_entry_type(tar::EntryType::new(kind));
    let mut data = bytes.to_vec();
    data.push(0);
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append(&header, &data[..]).unwrap();
}

/// One entry stored under the raw `name` (bytes as they are, through a long
/// name header when needed), with the raw link target `link`.
fn entry(
    tar: &mut tar::Builder<Vec<u8>>,
    name: &[u8],
    kind: tar::EntryType,
    link: Option<&[u8]>,
    data: &[u8],
) {
    if name.len() > 99 || name.contains(&0) {
        long(tar, b'L', name);
    }
    if let Some(link) = link
        && link.len() > 99
    {
        long(tar, b'K', link);
    }
    let mut header = tar::Header::new_gnu();
    {
        let gnu = header.as_gnu_mut().unwrap();
        let short: Vec<u8> = name
            .iter()
            .copied()
            .take_while(|&b| b != 0)
            .take(99)
            .collect();
        gnu.name[..short.len()].copy_from_slice(&short);
        if let Some(link) = link {
            let short = &link[..link.len().min(99)];
            gnu.linkname[..short.len()].copy_from_slice(short);
        }
    }
    header.set_entry_type(kind);
    header.set_size(data.len() as u64);
    header.set_mode(if kind.is_dir() { 0o755 } else { 0o644 });
    header.set_mtime(1_256_386_342);
    if kind == tar::EntryType::Char {
        header.set_device_major(1).unwrap();
        header.set_device_minor(3).unwrap();
    }
    header.set_cksum();
    tar.append(&header, data).unwrap();
}

fn file(tar: &mut tar::Builder<Vec<u8>>, name: &[u8], data: &[u8]) {
    entry(tar, name, tar::EntryType::Regular, None, data);
}

fn symlink(tar: &mut tar::Builder<Vec<u8>>, name: &[u8], target: &[u8]) {
    entry(tar, name, tar::EntryType::Symlink, Some(target), b"");
}

/// The names of the archive, with `escaping` the links that leave it (an
/// absolute target, `..` out of it), which Unpack refuses.
fn fixture(escaping: bool) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    entry(&mut tar, b"./", tar::EntryType::Directory, None, b"");
    file(&mut tar, MAILDIR, b"maildir");
    file(&mut tar, b"./fp/www.example:80.cnf", b"cnf");
    file(&mut tar, b"./caf\xe9.txt", b"latin1");
    file(&mut tar, b"/var/www/x", b"absolute");
    file(&mut tar, b"a/../b", b"dotdot");
    file(&mut tar, b"../../etc/passwd", b"escape");
    file(&mut tar, b"back\\slash", b"backslash");
    file(&mut tar, "l/".repeat(2500).as_bytes(), b"too long");
    file(&mut tar, b"nul\0name", b"nul");
    file(&mut tar, b"dup.txt", b"one");
    file(&mut tar, b"./dup.txt", b"two");
    file(&mut tar, b"clash", b"file");
    file(&mut tar, b"clash/inner", b"inner");
    file(&mut tar, b"top.txt", b"top");
    file(&mut tar, b"./public_html/index.html", b"index");
    file(&mut tar, b"./public_html/sub/page.txt", b"page");
    symlink(&mut tar, b"./www", b"public_html");
    symlink(&mut tar, b"./public_html/up", b"../top.txt");
    symlink(&mut tar, b"./loop1", b"loop2");
    symlink(&mut tar, b"./loop2", b"loop1");
    symlink(&mut tar, b"./public_html/again", b"..");
    entry(
        &mut tar,
        b"./hard",
        tar::EntryType::Link,
        Some(b"./public_html/index.html"),
        b"",
    );
    entry(&mut tar, b"./fifo", tar::EntryType::Fifo, None, b"");
    entry(&mut tar, b"./tty", tar::EntryType::Char, None, b"");
    if escaping {
        symlink(&mut tar, b"./abs", b"/etc/passwd");
        symlink(&mut tar, b"./out", b"../../outside");
    }
    tar.into_inner().unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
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

/// A temporary root holding the archive, the destination folder and a
/// canary file next to it, which nothing may touch.
struct Root {
    dir: tempfile::TempDir,
}

impl Root {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("canary"), b"canary").unwrap();
        fs::create_dir(dir.path().join("dest")).unwrap();
        Self { dir }
    }

    fn archive(&self, name: &str, bytes: &[u8]) -> Location {
        let path = self.dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        Location::local(path)
    }

    fn dest(&self) -> PathBuf {
        self.dir.path().join("dest")
    }

    /// Nothing but the archives and the destination's contents is new, and
    /// the canary is unchanged.
    fn assert_contained(&self, archives: &[&str]) {
        let mut outside = Vec::new();
        for entry in walkdir::WalkDir::new(self.dir.path()).min_depth(1) {
            let entry = entry.unwrap();
            let relative = entry.path().strip_prefix(self.dir.path()).unwrap();
            let first = relative.components().next().unwrap().as_os_str();
            if first != "dest" && first != "canary" && !archives.iter().any(|name| first == *name) {
                outside.push(relative.to_path_buf());
            }
        }
        assert!(
            outside.is_empty(),
            "written outside the destination: {outside:?}"
        );
        assert_eq!(fs::read(self.dir.path().join("canary")).unwrap(), b"canary");
    }

    /// Every file under the destination, relative to it.
    fn written(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = walkdir::WalkDir::new(self.dest())
            .min_depth(1)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| !entry.file_type().is_dir())
            .map(|entry| {
                entry
                    .path()
                    .strip_prefix(self.dest())
                    .unwrap()
                    .to_path_buf()
            })
            .collect();
        files.sort();
        files
    }
}

fn run<T: Operation + 'static>(operation: T) -> (Vec<String>, Outcome) {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                questions.push(match question {
                    JobQuestion::Conflict { dst, .. } => format!("conflict {dst}"),
                    JobQuestion::Error { err, .. } => format!("error {err}"),
                    other => format!("{other:?}"),
                });
                let _ = reply.send(Answer::Skip);
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (questions, outcome),
            _ => {}
        }
    }
}

#[test]
fn unsafe_names_are_listed_under_safe_names() {
    let root = Root::new();
    let container = root.archive("backup.tar", &fixture(true));
    let vfs = ArchiveVfs::default();
    let outside = outside_folder_name();
    let mut expected = vec![
        "abs",
        "back\\slash",
        "b",
        "caf\u{FFFD}.txt",
        "clash",
        "clash (2)",
        "dup.txt",
        "fifo",
        "fp",
        "hard",
        "loop1",
        "loop2",
        "mail",
        "out",
        "public_html",
        "top.txt",
        "tty",
        "var",
        "www",
        outside.as_str(),
    ];
    expected.sort_unstable();
    assert_eq!(names(&vfs, &at(&container, "")), expected);
    // `a/../b` is `b`: the folder `a` it names on the way is not made.
    assert!(vfs.stat(&at(&container, "a")).is_err());
    assert_eq!(read(&vfs, &at(&container, SHOWN_MAILDIR)), b"maildir");
    assert_eq!(read(&vfs, &at(&container, "fp/www.example:80.cnf")), b"cnf");
    assert_eq!(read(&vfs, &at(&container, "var/www/x")), b"absolute");
    assert_eq!(read(&vfs, &at(&container, "b")), b"dotdot");
    assert_eq!(
        read(
            &vfs,
            &at(&container, Path::new(&outside).join("etc/passwd"))
        ),
        b"escape"
    );
    assert_eq!(read(&vfs, &at(&container, "back\\slash")), b"backslash");
    // A name that is not UTF-8 keeps its bytes.
    let latin1 = Path::new(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    assert_eq!(read(&vfs, &at(&container, latin1)), b"latin1");
    // TAR: the member stored again replaces the earlier one.
    assert_eq!(read(&vfs, &at(&container, "dup.txt")), b"two");
    // A file and a folder of one name both stay.
    assert_eq!(read(&vfs, &at(&container, "clash")), b"file");
    assert_eq!(read(&vfs, &at(&container, "clash (2)/inner")), b"inner");
    // The notice: what was changed, what was left out.
    let report = vfs
        .name_report(&container, &CancelToken::default())
        .unwrap();
    let renamed: Vec<_> = report
        .renamed
        .iter()
        .map(|renamed| {
            (
                renamed.stored.as_str(),
                renamed.shown.to_string_lossy().into_owned(),
            )
        })
        .collect();
    assert_eq!(
        renamed,
        [
            ("/var/www/x", "var/www/x".to_owned()),
            ("a/../b", "b".to_owned()),
            ("../../etc/passwd", format!("{outside}/etc/passwd")),
            ("clash/inner", "clash (2)/inner".to_owned()),
        ]
    );
    assert_eq!(report.renamed_count, 4);
    assert_eq!(report.skipped_count, 2, "{:?}", report.skipped);
    // The properties tell the stored name.
    let entry = vfs.stat(&at(&container, "b")).unwrap();
    assert_eq!(
        entry
            .property(lcmd_core::vfs::archive::keys::STORED_NAME)
            .and_then(|value| value.as_text().map(str::to_owned))
            .as_deref(),
        Some("a/../b")
    );
    let entry = vfs.stat(&at(&container, latin1)).unwrap();
    assert_eq!(
        entry
            .property(lcmd_core::vfs::archive::keys::STORED_NAME)
            .and_then(|value| value.as_text().map(str::to_owned))
            .as_deref(),
        Some("./caf\\xE9.txt")
    );
    root.assert_contained(&["backup.tar"]);
}

#[test]
fn links_are_followed_inside_the_archive_only() {
    let root = Root::new();
    let container = root.archive("backup.tar", &fixture(true));
    let vfs = ArchiveVfs::default();
    let kind = |name: &str| vfs.stat(&at(&container, name)).unwrap().kind;
    let link = |broken: bool, to_dir: bool, target: &str| EntryKind::Symlink {
        target: target.into(),
        broken,
        to_dir,
    };
    assert_eq!(kind("www"), link(false, true, "public_html"));
    assert_eq!(kind("public_html/up"), link(false, false, "../top.txt"));
    assert_eq!(kind("abs"), link(true, false, "/etc/passwd"));
    assert_eq!(kind("out"), link(true, false, "../../outside"));
    // A loop is bounded.
    assert_eq!(kind("loop1"), link(true, false, "loop2"));
    // Entering a link to a folder lists that folder under the link's path.
    assert_eq!(
        names(&vfs, &at(&container, "www")),
        ["again", "index.html", "sub", "up"]
    );
    assert_eq!(read(&vfs, &at(&container, "www/sub/page.txt")), b"page");
    let entry = vfs.stat(&at(&container, "www/index.html")).unwrap();
    assert_eq!(entry.location, at(&container, "www/index.html"));
    // Links inside a followed folder resolve from where they are stored.
    assert_eq!(read(&vfs, &at(&container, "www/up")), b"top");
    assert_eq!(read(&vfs, &at(&container, "public_html/up")), b"top");
    // A link to a folder above it can be entered, but only so deep.
    let deep = "www/again/".repeat(10) + "top.txt";
    assert_eq!(read(&vfs, &at(&container, &deep)), b"top");
    let too_deep = "www/again/".repeat(30) + "top.txt";
    assert!(vfs.open_read(&at(&container, &too_deep)).is_err());
    // Links that leave the archive or loop are never opened.
    for name in ["abs", "out", "loop1"] {
        assert!(vfs.open_read(&at(&container, name)).is_err(), "{name}");
        assert!(
            vfs.stat(&at(&container, format!("{name}/x"))).is_err(),
            "{name}"
        );
    }
    // A hard link opens as the file it names.
    assert_eq!(kind("hard"), EntryKind::File);
    assert_eq!(read(&vfs, &at(&container, "hard")), b"index");
    // Special files are listed, never read.
    for name in ["fifo", "tty"] {
        assert_eq!(kind(name), EntryKind::Special, "{name}");
        assert!(vfs.open_read(&at(&container, name)).is_err(), "{name}");
    }
}

#[test]
fn copying_writes_each_member_once_under_the_destination() {
    let root = Root::new();
    let container = root.archive("backup.tar", &fixture(true));
    let outside = outside_folder_name();
    let latin1 = PathBuf::from(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    let cases: Vec<(PathBuf, &[u8])> = vec![
        (PathBuf::from(SHOWN_MAILDIR), b"maildir"),
        (PathBuf::from("fp/www.example:80.cnf"), b"cnf"),
        (latin1, b"latin1"),
        (PathBuf::from("var/www/x"), b"absolute"),
        (PathBuf::from("b"), b"dotdot"),
        (Path::new(&outside).join("etc/passwd"), b"escape"),
        (PathBuf::from("back\\slash"), b"backslash"),
        (PathBuf::from("dup.txt"), b"two"),
        (PathBuf::from("clash (2)/inner"), b"inner"),
        (PathBuf::from("hard"), b"index"),
        (PathBuf::from("public_html/up"), b"top"),
        (PathBuf::from("www/sub/page.txt"), b"page"),
    ];
    for (member, data) in cases {
        let dest = root.dest();
        fs::remove_dir_all(&dest).unwrap();
        fs::create_dir(&dest).unwrap();
        let (questions, outcome) = run(Copy::new(
            vec![at(&container, &member)],
            Location::local(&dest),
        ));
        assert_eq!(outcome, Outcome::Ok, "{member:?}: {questions:?}");
        let name = PathBuf::from(member.file_name().unwrap());
        assert_eq!(root.written(), std::slice::from_ref(&name), "{member:?}");
        assert_eq!(fs::read(dest.join(&name)).unwrap(), data, "{member:?}");
        root.assert_contained(&["backup.tar"]);
    }
    // A link to a folder copies the folder it leads to; the link to the
    // folder above, inside it, is skipped (no endless copy).
    let dest = root.dest();
    fs::remove_dir_all(&dest).unwrap();
    fs::create_dir(&dest).unwrap();
    let (_, outcome) = run(Copy::new(
        vec![at(&container, "www")],
        Location::local(&dest),
    ));
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(
        root.written(),
        [
            PathBuf::from("www/index.html"),
            PathBuf::from("www/sub/page.txt"),
            PathBuf::from("www/up"),
        ]
    );
    assert!(fs::symlink_metadata(dest.join("www")).unwrap().is_dir());
    root.assert_contained(&["backup.tar"]);
    // Links that leave the archive and loops are not copied.
    for name in ["abs", "out", "loop1"] {
        fs::remove_dir_all(&dest).unwrap();
        fs::create_dir(&dest).unwrap();
        let (_, outcome) = run(Copy::new(
            vec![at(&container, name)],
            Location::local(&dest),
        ));
        assert!(!outcome.is_success(), "{name}: {outcome:?}");
        assert!(root.written().is_empty(), "{name}");
    }
    root.assert_contained(&["backup.tar"]);
}

#[test]
fn unpacking_writes_the_names_shown_under_the_destination() {
    let root = Root::new();
    let container = root.archive("backup.tar", &fixture(false));
    let Location::Local(archive) = &container else {
        unreachable!()
    };
    let (questions, outcome) =
        run(Unpack::new(archive.clone(), root.dest())
            .with_conflict_policy(ConflictPolicy::Overwrite));
    // FIFOs, devices and names that cannot be represented are skipped.
    assert!(
        matches!(outcome, Outcome::Partial { .. }),
        "{outcome:?} {questions:?}"
    );
    root.assert_contained(&["backup.tar"]);
    let dest = root.dest();
    let outside = outside_folder_name();
    for (member, data) in [
        (PathBuf::from(SHOWN_MAILDIR), &b"maildir"[..]),
        (PathBuf::from("fp/www.example:80.cnf"), b"cnf"),
        (
            PathBuf::from(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")),
            b"latin1",
        ),
        (PathBuf::from("var/www/x"), b"absolute"),
        (PathBuf::from("b"), b"dotdot"),
        (Path::new(&outside).join("etc/passwd"), b"escape"),
        (PathBuf::from("back\\slash"), b"backslash"),
        (PathBuf::from("dup.txt"), b"two"),
        (PathBuf::from("clash"), b"file"),
        (PathBuf::from("clash (2)/inner"), b"inner"),
        (PathBuf::from("hard"), b"index"),
        (PathBuf::from("www/index.html"), b"index"),
        (PathBuf::from("public_html/up"), b"top"),
    ] {
        assert_eq!(fs::read(dest.join(&member)).unwrap(), data, "{member:?}");
    }
    assert!(fs::symlink_metadata(dest.join("www")).unwrap().is_symlink());
    for name in ["fifo", "tty"] {
        assert!(fs::symlink_metadata(dest.join(name)).is_err(), "{name}");
    }
    // Selecting members by the names shown.
    let dest = root.dir.path().join("dest/selected");
    let (_, outcome) = run(Unpack::new(archive.clone(), &dest)
        .selected(vec![
            Path::new(&outside).join("etc"),
            PathBuf::from("clash (2)"),
            PathBuf::from(SHOWN_MAILDIR),
        ])
        .with_conflict_policy(ConflictPolicy::Overwrite));
    assert!(outcome.is_success(), "{outcome:?}");
    let mut written: Vec<PathBuf> = walkdir::WalkDir::new(&dest)
        .min_depth(1)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().strip_prefix(&dest).unwrap().to_path_buf())
        .collect();
    written.sort();
    let mut expected = vec![
        Path::new(&outside).join("etc/passwd"),
        PathBuf::from("clash (2)/inner"),
        PathBuf::from(SHOWN_MAILDIR),
    ];
    expected.sort();
    assert_eq!(written, expected);
    root.assert_contained(&["backup.tar"]);
}

#[test]
fn links_that_leave_the_archive_are_not_unpacked() {
    let root = Root::new();
    let container = root.archive("backup.tar", &fixture(true));
    let Location::Local(archive) = &container else {
        unreachable!()
    };
    let (_, outcome) =
        run(Unpack::new(archive.clone(), root.dest())
            .with_conflict_policy(ConflictPolicy::Overwrite));
    let Outcome::Partial { links, .. } = outcome else {
        panic!("{outcome:?}")
    };
    let left_out: Vec<_> = links.listed().iter().map(|link| &link.location).collect();
    assert_eq!(left_out, [&at(&container, "abs"), &at(&container, "out")]);
    assert_eq!(fs::read(root.dest().join("top.txt")).unwrap(), b"top");
    root.assert_contained(&["backup.tar"]);
    assert!(fs::symlink_metadata(root.dest().join("abs")).is_err());
}

#[test]
fn nested_archives_follow_the_same_rules() {
    let root = Root::new();
    let mut outer = tar::Builder::new(Vec::new());
    file(&mut outer, b"./fp/www.example:80.cnf", b"cnf");
    file(&mut outer, b"./homedir.tar", &fixture(true));
    let container = root.archive("backup.tar.gz", &gzip(&outer.into_inner().unwrap()));
    let vfs = ArchiveVfs::default();
    assert_eq!(names(&vfs, &at(&container, "")), ["fp", "homedir.tar"]);
    let inner = at(&container, "homedir.tar");
    assert!(names(&vfs, &at(&inner, "")).contains(&"mail".to_owned()));
    assert_eq!(read(&vfs, &at(&inner, SHOWN_MAILDIR)), b"maildir");
    assert_eq!(read(&vfs, &at(&inner, "www/index.html")), b"index");
    assert_eq!(
        vfs.name_report(&inner, &CancelToken::default())
            .unwrap()
            .renamed_count,
        4
    );
    let dest = root.dest();
    let (questions, outcome) = run(Copy::new(
        vec![at(&inner, SHOWN_MAILDIR), at(&inner, "www/index.html")],
        Location::local(&dest),
    ));
    assert_eq!(outcome, Outcome::Ok, "{questions:?}");
    assert_eq!(
        root.written(),
        [
            PathBuf::from("1256386342.M185761P70893.host,S=1574,W=1623:2,ST"),
            PathBuf::from("index.html"),
        ]
    );
    root.assert_contained(&["backup.tar.gz"]);
}

#[test]
fn zip_names_are_made_safe_too() {
    let root = Root::new();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (name, data) in [
        ("/abs.txt", &b"abs"[..]),
        ("../up.txt", b"up"),
        ("host:80.cnf", b"cnf"),
        ("x/../y.txt", b"y"),
        ("y.txt", b"second y"),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    let container = root.archive("names.zip", &zip.finish().unwrap().into_inner());
    let vfs = ArchiveVfs::default();
    let outside = outside_folder_name();
    let mut expected = vec![
        "abs.txt",
        "host:80.cnf",
        "y.txt",
        "y (2).txt",
        outside.as_str(),
    ];
    expected.sort_unstable();
    assert_eq!(names(&vfs, &at(&container, "")), expected);
    assert_eq!(read(&vfs, &at(&container, "y.txt")), b"y");
    assert_eq!(read(&vfs, &at(&container, "y (2).txt")), b"second y");
    let Location::Local(archive) = &container else {
        unreachable!()
    };
    let (_, outcome) =
        run(Unpack::new(archive.clone(), root.dest())
            .with_conflict_policy(ConflictPolicy::Overwrite));
    assert!(outcome.is_success(), "{outcome:?}");
    let mut expected = vec![
        PathBuf::from("abs.txt"),
        PathBuf::from("host:80.cnf"),
        PathBuf::from("y.txt"),
        PathBuf::from("y (2).txt"),
        Path::new(&outside).join("up.txt"),
    ];
    expected.sort();
    assert_eq!(root.written(), expected);
    assert_eq!(
        fs::read(root.dest().join("y (2).txt")).unwrap(),
        b"second y"
    );
    root.assert_contained(&["names.zip"]);
}

//! Symbolic links in archives that 7-Zip unpacks: harmless ones are created,
//! also with a `..` (which 7-Zip 25.01 and later refuse), and nothing gets out
//! of the destination. The hostile archives are RAR 5 files written here byte by
//! byte, as no tool makes them; their members are stored, so 7-Zip needs no RAR
//! decoder.
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use super::external::parse_external_listing;
use super::external_links::StoredLink;
use super::extract::set_symlink_mtime;
use super::left_out_tests::{Place, assert_left_out, links_below};
use super::tests::{await_job, await_job_answering, files_below, have, manager, pack_with};
use super::{PackFormat, PackOptions, TestArchive, Unpack};
use crate::jobs::{ConflictPolicy, Outcome};

const REGULAR: u64 = 0o100_644;
const SYMLINK: u64 = 0o120_777;

fn vint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap();
        value >>= 7;
        if value == 0 {
            bytes.push(byte);
            return bytes;
        }
        bytes.push(byte | 0x80);
    }
}

fn block(body: &[u8]) -> Vec<u8> {
    let mut header = vint(body.len() as u64);
    header.extend_from_slice(body);
    let mut bytes = crc32fast::hash(&header).to_le_bytes().to_vec();
    bytes.extend(header);
    bytes
}

/// A member: its data, or a redirection (1: symbolic link, 4: hard link, 5:
/// copy) and its target.
fn member(name: &str, mode: u64, redirection: Option<(u64, &str)>, data: &[u8]) -> Vec<u8> {
    let extra = redirection.map_or_else(Vec::new, |(kind, target)| {
        let mut record = [vint(5), vint(kind), vint(0), vint(target.len() as u64)].concat();
        record.extend_from_slice(target.as_bytes());
        [vint(record.len() as u64), record].concat()
    });
    let mut body = vint(2);
    if extra.is_empty() {
        body.extend(vint(2));
    } else {
        body.extend(vint(3));
        body.extend(vint(extra.len() as u64));
    }
    body.extend(vint(data.len() as u64));
    body.extend(vint(6));
    body.extend(vint(data.len() as u64));
    body.extend(vint(mode));
    body.extend(1_600_000_000_u32.to_le_bytes());
    body.extend(crc32fast::hash(data).to_le_bytes());
    body.extend(vint(0));
    body.extend(vint(1));
    body.extend(vint(name.len() as u64));
    body.extend_from_slice(name.as_bytes());
    body.extend(extra);
    let mut bytes = block(&body);
    bytes.extend_from_slice(data);
    bytes
}

fn file(name: &str, data: &[u8]) -> Vec<u8> {
    member(name, REGULAR, None, data)
}

fn link(name: &str, target: &str) -> Vec<u8> {
    member(name, SYMLINK, Some((1, target)), b"")
}

fn hard_link(name: &str, target: &str) -> Vec<u8> {
    member(name, REGULAR, Some((4, target)), b"")
}

fn folder(name: &str) -> Vec<u8> {
    let mut body = [vint(2), vint(0), vint(1), vint(0), vint(0o040_755)].concat();
    body.extend([vint(0), vint(1), vint(name.len() as u64)].concat());
    body.extend_from_slice(name.as_bytes());
    block(&body)
}

fn rar(path: &Path, members: &[Vec<u8>]) {
    let mut bytes = b"Rar!\x1a\x07\x01\x00".to_vec();
    bytes.extend(block(&[vint(1), vint(0), vint(0)].concat()));
    bytes.extend(members.concat());
    bytes.extend(block(&[vint(5), vint(0), vint(0)].concat()));
    fs::write(path, bytes).unwrap();
}

fn tool(program: &str, folder: &Path, arguments: &[&str]) {
    let status = Command::new(program)
        .args(arguments)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{program} {arguments:?}");
}

fn target_of(path: &Path) -> PathBuf {
    fs::read_link(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Links that stay inside: with `..`, to folders, deeper, dangling, with names
/// that a list of members could misread, and files with the same last name.
const LINKS: &[(&str, &str)] = &[
    ("a/link", "../b/file"),
    ("a/folder", "../b"),
    ("a/deep/up", "../../b/file"),
    ("a/beside", "own"),
    ("a/nothing", "../b/none"),
    ("a/st*r", "../b/file"),
    ("a/q\"uote", "../b/file"),
    ("a/ż end ", "../b/file"),
    ("link", "b/file"),
];
const FILES: &[(&str, &str)] = &[
    ("a/own", "own"),
    ("a/star", "star"),
    ("b/file", "data"),
    ("b/link", "not a link"),
    ("b/a/link", "not a link either"),
];

fn tree(root: &Path) -> PathBuf {
    let source = root.join("source");
    fs::create_dir_all(source.join("a/deep")).unwrap();
    fs::create_dir_all(source.join("b/a")).unwrap();
    for (name, data) in FILES {
        fs::write(source.join(name), data).unwrap();
    }
    for (name, target) in LINKS {
        symlink(target, source.join(name)).unwrap();
        set_symlink_mtime(
            &source.join(name),
            UNIX_EPOCH + Duration::from_secs(1_600_000_000),
        )
        .unwrap();
    }
    source
}

fn assert_tree(target: &Path) {
    assert_tree_with(target, LINKS);
}

fn assert_tree_with(target: &Path, links: &[(&str, &str)]) {
    for (name, data) in FILES {
        let path = target.join(name);
        assert!(fs::symlink_metadata(&path).unwrap().is_file(), "{name}");
        assert_eq!(fs::read_to_string(&path).unwrap(), *data, "{name}");
    }
    for (name, to) in links {
        let path = target.join(name);
        assert_eq!(target_of(&path), Path::new(to), "{name}");
        assert_eq!(
            fs::symlink_metadata(&path).unwrap().modified().unwrap(),
            UNIX_EPOCH + Duration::from_secs(1_600_000_000),
            "{name}"
        );
    }
    let entries = walkdir::WalkDir::new(target)
        .into_iter()
        .filter(|entry| !entry.as_ref().unwrap().file_type().is_dir())
        .count();
    assert_eq!(entries, FILES.len() + links.len());
}

#[test]
fn harmless_links_of_a_7z_archive_are_unpacked() {
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = tree(root.path());
    // Packed by 7-Zip and by lcmd.
    tool(
        "7z",
        &source,
        &["a", "-snl", "../tool.7z", "a", "b", "link"],
    );
    let packed = root.path().join("lcmd.7z");
    let options = PackOptions {
        format: PackFormat::SevenZip,
        ..PackOptions::default()
    };
    assert_eq!(pack_with(&source, &packed, options), Outcome::Ok);
    for (archive, inside) in [("tool.7z", ""), ("lcmd.7z", "source")] {
        let target = root.path().join("out").join(archive);
        let outcome = await_job(&manager(), Unpack::new(root.path().join(archive), &target));
        assert_eq!(outcome, Outcome::Ok, "{archive}");
        assert_tree(&target.join(inside));
    }
}

#[test]
fn harmless_links_of_a_spanned_zip_archive_are_unpacked() {
    if !have("7z") || !have("zip") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = tree(root.path());
    // The tools of some systems do not agree on the encoding of such a name.
    let links: Vec<_> = LINKS
        .iter()
        .copied()
        .filter(|(name, _)| name.is_ascii())
        .collect();
    fs::remove_file(source.join("a/ż end ")).unwrap();
    // Larger than a part of 64 KiB, the least `zip` makes.
    let noise: Vec<u8> = (0..60_000_u32)
        .flat_map(|index| crc32fast::hash(&index.to_le_bytes()).to_le_bytes())
        .collect();
    fs::write(source.join("noise"), &noise).unwrap();
    tool("zip", &source, &["-qry", "-s", "64k", "../parts.zip", "."]);
    assert!(root.path().join("parts.z01").exists());
    let target = root.path().join("out");
    let outcome = await_job(
        &manager(),
        Unpack::new(root.path().join("parts.zip"), &target),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(target.join("noise")).unwrap(), noise);
    fs::remove_file(target.join("noise")).unwrap();
    assert_tree_with(&target, &links);
}

#[test]
fn links_of_an_encrypted_7z_archive_need_the_password_once() {
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = tree(root.path());
    for (name, hide) in [("names.7z", "-mhe=on"), ("data.7z", "-mhe=off")] {
        let archive = format!("../{name}");
        tool(
            "7z",
            &source,
            &["a", "-snl", "-psecret", hide, &archive, "."],
        );
        let target = root.path().join("out").join(name);
        let (outcome, asked) = await_job_answering(
            &manager(),
            Unpack::new(root.path().join(name), &target),
            &["wrong", "secret"],
        );
        assert_eq!(outcome, Outcome::Ok, "{name}");
        assert_eq!(asked.len(), 2, "{name}");
        assert_tree(&target);
    }
}

#[test]
fn selected_links_and_folders_of_links_are_unpacked() {
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = tree(root.path());
    // Not selected, so it is in no one's way.
    symlink("/etc/passwd", source.join("absolute")).unwrap();
    tool("7z", &source, &["a", "-snl", "../some.7z", "."]);
    let target = root.path().join("out");
    let mut unpack = Unpack::new(root.path().join("some.7z"), &target);
    unpack.selected = Some(vec!["a/deep".into(), "a/link".into(), "b/file".into()]);
    assert_eq!(await_job(&manager(), unpack), Outcome::Ok);
    assert_eq!(
        target_of(&target.join("a/deep/up")),
        Path::new("../../b/file")
    );
    assert_eq!(fs::read_to_string(target.join("a/link")).unwrap(), "data");
    assert!(fs::symlink_metadata(target.join("absolute")).is_err());
    assert!(fs::symlink_metadata(target.join("a/st*r")).is_err());
}

#[test]
fn harmless_links_of_a_rar_archive_are_unpacked() {
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("links.rar");
    rar(
        &archive,
        &[
            link("a/link", "../b/file"),
            link("a/folder", "../b"),
            link("link", "b/file"),
            file("b/file", b"data"),
            file("b/link", b"not a link"),
            hard_link("hard", "b/file"),
        ],
    );
    let target = root.path().join("out");
    let outcome = await_job(&manager(), Unpack::new(&archive, &target));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(target_of(&target.join("a/link")), Path::new("../b/file"));
    assert_eq!(target_of(&target.join("a/folder")), Path::new("../b"));
    assert_eq!(target_of(&target.join("link")), Path::new("b/file"));
    assert_eq!(fs::read(target.join("b/link")).unwrap(), b"not a link");
    assert_eq!(fs::read(target.join("hard")).unwrap(), b"data");
}

const BENEATH: &str = "entries beneath a symbolic link";
const TWICE: &str = "duplicate member paths";

#[test]
fn links_out_of_the_destination_are_left_out_of_a_7z_archive() {
    if !have("7z") {
        return;
    }
    let place = Place::new();
    let source = place.path("source");
    fs::create_dir_all(source.join("a/b")).unwrap();
    fs::write(source.join("a/file"), "data").unwrap();
    let links = [
        ("absolute", "/etc/passwd"),
        ("up", "../secret"),
        ("a/climb", "../../secret"),
        ("a/chain", "b/../../../secret"),
        ("a/drive", "C:\\Users"),
        ("a/share", "\\\\server\\share"),
    ];
    for (name, to) in links {
        symlink(to, source.join(name)).unwrap();
    }
    symlink("file", source.join("a/good")).unwrap();
    tool("7z", &source, &["a", "-snl", "../bad.7z", "."]);
    let archive = place.path("bad.7z");
    assert_left_out(&place.unpack(&archive), &archive, &links);
    assert_eq!(place.data(), ["data"]);
    assert_eq!(links_below(&place.path("out")), [Path::new("a/good")]);
    place.assert_untouched();
    let test = await_job(&manager(), TestArchive::new(&archive));
    assert_eq!(test, Outcome::Ok);
}

/// Archives whose links must not refuse the rest: the members, the links left
/// out, the data of the files that arrive and the links that are made.
type Hostile = (
    &'static str,
    Vec<Vec<u8>>,
    Vec<(&'static str, &'static str)>,
    Vec<&'static str>,
    Vec<&'static str>,
);

fn hostile_archives() -> Vec<Hostile> {
    vec![
        (
            "every kind of link that leads out",
            vec![
                file("first", b"first"),
                link("absolute", "/etc/passwd"),
                link("climb", "../secret"),
                link("a/up", ".."),
                link("chain", "a/up/../secret"),
                hard_link("hard-absolute", "/etc/passwd"),
                hard_link("hard-climb", "../secret"),
                hard_link("hard-link", "climb"),
                hard_link("hard-nothing", "none"),
                hard_link("hard-good", "first"),
                file("last", b"last"),
            ],
            vec![
                ("absolute", "/etc/passwd"),
                ("climb", "../secret"),
                ("chain", "a/up/../secret"),
                ("hard-absolute", "outside the destination folder"),
                ("hard-climb", "outside the destination folder"),
                ("hard-link", "was not unpacked: climb"),
                ("hard-nothing", "was not unpacked: none"),
            ],
            vec!["first", "first", "last"],
            vec!["a/up"],
        ),
        (
            "members beneath a link that is left out",
            vec![
                link("a", "../outside"),
                file("a/file", b"beneath"),
                link("a/b", "/etc"),
                file("a/b/c", b"deeper"),
                link("a/good", "file"),
                hard_link("hard", "a/file"),
                file("last", b"last"),
            ],
            vec![("a", "../outside"), ("a/b", "/etc")],
            vec!["beneath", "beneath", "deeper", "last"],
            vec!["a/good"],
        ),
        (
            "a link, then a folder of its name",
            vec![
                link("a", "../outside"),
                folder("a"),
                file("a/file", b"inside"),
                file("last", b"last"),
            ],
            vec![("a", "../outside")],
            vec!["inside", "last"],
            vec![],
        ),
        (
            "a folder, then a link of its name",
            vec![
                folder("a"),
                file("a/file", b"inside"),
                link("a", "../outside"),
            ],
            vec![("a", "../outside")],
            vec!["inside"],
            vec![],
        ),
        (
            "a hard link that leads out, then a folder of its name",
            vec![
                hard_link("a", "../secret"),
                file("a/file", b"inside"),
                file("last", b"last"),
            ],
            vec![("a", "../secret")],
            vec!["inside", "last"],
            vec![],
        ),
        (
            "a hard link to an accepted link",
            vec![
                file("b/file", b"x"),
                link("a/link", "../b/file"),
                hard_link("hard", "a/link"),
            ],
            vec![("hard", "was not unpacked: a/link")],
            vec!["x"],
            vec!["a/link"],
        ),
    ]
}

fn assert_hostile_archives_unpack() {
    for (what, members, left_out, data, links) in hostile_archives() {
        eprintln!("{what}");
        let place = Place::new();
        let archive = place.path("a.rar");
        rar(&archive, &members);
        assert_left_out(&place.unpack(&archive), &archive, &left_out);
        assert_eq!(place.data(), data, "{what}");
        let links: Vec<_> = links.into_iter().map(PathBuf::from).collect();
        assert_eq!(links_below(&place.path("out")), links, "{what}");
        place.assert_untouched();
        let staged = fs::symlink_metadata(place.path("out/a"));
        assert!(staged.is_err() || staged.unwrap().is_dir(), "{what}");
    }
}

#[test]
fn hostile_links_of_a_rar_archive_are_left_out() {
    if have("7z") {
        assert_hostile_archives_unpack();
    }
}

/// The same with `unrar`, which is used only where 7-Zip is missing: this test
/// runs itself again with nothing else to be found.
#[test]
fn hostile_links_of_a_rar_archive_are_left_out_by_unrar() {
    const ONLY_UNRAR: &str = "LCMD_TEST_ONLY_UNRAR";
    if std::env::var_os(ONLY_UNRAR).is_some() {
        assert!(!have("7z") && !have("7zz"));
        assert_hostile_archives_unpack();
        return;
    }
    let tools = crate::vfs::rar::detect_tools(None);
    let Some(unrar) = tools
        .iter()
        .find(|tool| tool.kind == crate::vfs::rar::ToolKind::Unrar)
    else {
        eprintln!("skipped: no unrar");
        return;
    };
    let programs = tempfile::tempdir().unwrap();
    symlink(&unrar.path, programs.path().join("unrar")).unwrap();
    let name = std::thread::current().name().unwrap().to_owned();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([&name, "--exact", "--nocapture"])
        .env("PATH", programs.path())
        .env(ONLY_UNRAR, "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
}

/// What is not a matter of a link that can be left out still refuses the
/// archive, before anything is in the destination.
#[test]
fn members_beneath_a_link_that_is_made_refuse_the_archive() {
    if !have("7z") {
        return;
    }
    for (reason, members) in [
        (
            BENEATH,
            vec![
                link("a/link", "../b"),
                file("a/link/file", b"x"),
                file("b/other", b"x"),
            ],
        ),
        (
            BENEATH,
            vec![
                link("a/up", ".."),
                link("b", "a/up"),
                file("b/outside/file", b"x"),
            ],
        ),
        (TWICE, vec![link("a", "b"), folder("a"), file("b", b"x")]),
        (
            TWICE,
            vec![file("a", b"x"), link("a", "../outside"), file("b", b"x")],
        ),
        (
            TWICE,
            vec![
                link("a", "../outside"),
                file("a/file", b"x"),
                link("a", "../outside"),
            ],
        ),
    ] {
        let place = Place::new();
        let archive = place.path("a.rar");
        rar(&archive, &members);
        let outcome = place.unpack(&archive);
        assert!(
            matches!(&outcome, Outcome::Failed(error) if error.contains(reason)),
            "{outcome:?}"
        );
        assert_eq!(files_below(&place.path("out")), [] as [PathBuf; 0]);
        place.assert_untouched();
    }
}

#[test]
fn a_link_with_an_endless_target_is_left_out() {
    if !have("7z") {
        return;
    }
    let long = format!("{}x", "d/".repeat(3000));
    let place = Place::new();
    let archive = place.path("a.rar");
    rar(&archive, &[link("a", &long), file("b", b"x")]);
    assert_left_out(
        &place.unpack(&archive),
        &archive,
        &[("a", "no usable path")],
    );
    assert_eq!(place.data(), ["x"]);
}

const UNIX: u32 = 0x8000;
const REPARSE: u32 = 0x400;

/// A member of a 7z archive: name, data (`None`: a folder) and attributes.
type Item = (&'static str, Option<Vec<u8>>, u32);

fn item(name: &'static str, data: &str) -> Item {
    (name, Some(data.into()), (0o100_644 << 16) | UNIX | 0x20)
}

fn item_link(name: &'static str, target: &str) -> Item {
    (name, Some(target.into()), (0o120_777 << 16) | UNIX | 0x20)
}

fn item_folder(name: &'static str) -> Item {
    (name, None, (0o040_755 << 16) | UNIX | 0x10)
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn length(bytes: &[u8]) -> [u8; 2] {
    u16::try_from(bytes.len()).unwrap().to_le_bytes()
}

fn reparse(name: &'static str, tag: u32, body: &[u8], extra: u32) -> Item {
    let data = [&tag.to_le_bytes()[..], &length(body), &[0, 0], body].concat();
    (name, Some(data), REPARSE | 0x20 | extra)
}

/// A symbolic link as Windows stores it.
fn windows_link(name: &'static str, target: &str) -> Item {
    let text = wide(target);
    let long = length(&text);
    let relative = u32::from(!target.starts_with('\\'));
    let body = [
        &[0, 0][..],
        &long,
        &long,
        &long,
        &relative.to_le_bytes(),
        &text,
        &text,
    ]
    .concat();
    reparse(name, 0xA000_000C, &body, 0)
}

fn junction(name: &'static str, target: &str) -> Item {
    let text = wide(target);
    let long = length(&text);
    let after = (u16::from_le_bytes(long) + 2).to_le_bytes();
    let body = [&[0, 0][..], &long, &after, &[0, 0], &text, &[0; 4]].concat();
    reparse(name, 0xA000_0003, &body, 0x10)
}

/// A symbolic link of the Windows Subsystem for Linux.
fn wsl_link(name: &'static str, target: &str) -> Item {
    let body = [&2_u32.to_le_bytes()[..], target.as_bytes()].concat();
    reparse(name, 0xA000_001D, &body, 0)
}

fn number(value: usize) -> Vec<u8> {
    let bytes = u32::try_from(value).unwrap().to_le_bytes();
    match value {
        0..0x80 => vec![bytes[0]],
        0x80..0x4000 => vec![0x80 | bytes[1], bytes[0]],
        _ => [&[0xE0][..], &bytes[..3]].concat(),
    }
}

fn bits(values: impl Iterator<Item = bool>) -> Vec<u8> {
    let values: Vec<_> = values.collect();
    values
        .chunks(8)
        .map(|chunk| {
            chunk.iter().enumerate().fold(
                0,
                |byte, (at, set)| {
                    if *set { byte | (0x80 >> at) } else { byte }
                },
            )
        })
        .collect()
}

/// A 7z archive of stored members, as 7-Zip itself does not make the odd ones.
fn seven_zip(path: &Path, items: &[Item]) {
    let files: Vec<&Vec<u8>> = items.iter().filter_map(|item| item.1.as_ref()).collect();
    let sizes: Vec<u8> = files.iter().flat_map(|data| number(data.len())).collect();
    let data: Vec<u8> = files.iter().flat_map(|data| data.iter().copied()).collect();
    let count = number(files.len());
    // The packed streams, a folder with the Copy method for each, their CRCs.
    let mut header = [
        &[1, 4, 6, 0][..],
        &count,
        &[9],
        &sizes,
        &[0, 7, 11],
        &count,
        &[0],
    ]
    .concat();
    for _ in &files {
        header.extend([1, 1, 0]);
    }
    header.push(12);
    header.extend(&sizes);
    header.extend([0, 8, 10, 1]);
    for data in &files {
        header.extend(crc32fast::hash(data).to_le_bytes());
    }
    header.extend([0, 0, 5]);
    header.extend(number(items.len()));
    let mut property = |kind: u8, value: &[u8]| {
        header.push(kind);
        header.extend(number(value.len()));
        header.extend(value);
    };
    // Entries without data: the folders.
    if files.len() < items.len() {
        property(14, &bits(items.iter().map(|item| item.1.is_none())));
    }
    let names = items
        .iter()
        .flat_map(|item| [wide(item.0), vec![0, 0]].concat());
    property(17, &std::iter::once(0).chain(names).collect::<Vec<_>>());
    let attributes = items.iter().flat_map(|item| item.2.to_le_bytes());
    property(
        21,
        &[1, 0].into_iter().chain(attributes).collect::<Vec<_>>(),
    );
    header.extend([0, 0]);
    let start = [
        &(data.len() as u64).to_le_bytes()[..],
        &(header.len() as u64).to_le_bytes(),
        &crc32fast::hash(&header).to_le_bytes(),
    ]
    .concat();
    let bytes = [
        &b"7z\xbc\xaf'\x1c\x00\x04"[..],
        &crc32fast::hash(&start).to_le_bytes(),
        &start,
        &data,
        &header,
    ]
    .concat();
    fs::write(path, bytes).unwrap();
}

/// Links whose target is the data of the member, with something in their
/// place or beneath them.
#[test]
fn members_beneath_left_out_links_of_a_7z_archive_are_unpacked() {
    if !have("7z") {
        return;
    }
    let place = Place::new();
    let archive = place.path("a.7z");
    seven_zip(
        &archive,
        &[
            item_link("a", "../outside"),
            item("a/file", "beneath"),
            item_folder("a/empty"),
            item_link("a/b", "../../outside"),
            item("a/b/c", "deeper"),
            item_link("a/good", "file"),
            item_link("same", "/etc"),
            item_folder("same"),
            item("same/inner", "inner"),
            item("last", "last"),
        ],
    );
    assert_left_out(
        &place.unpack(&archive),
        &archive,
        &[
            ("a", "../outside"),
            ("a/b", "../../outside"),
            ("same", "/etc"),
        ],
    );
    assert_eq!(place.data(), ["beneath", "deeper", "inner", "last"]);
    assert!(place.path("out/a/empty").is_dir());
    assert_eq!(links_below(&place.path("out")), [Path::new("a/good")]);
    place.assert_untouched();
    let test = await_job(&manager(), TestArchive::new(&archive));
    assert_eq!(test, Outcome::Ok);

    // A selection: only what belongs to it is unpacked and reported.
    let chosen = place.path("chosen");
    let mut unpack = Unpack::new(&archive, &chosen);
    unpack.selected = Some(vec!["a/b".into(), "last".into()]);
    let outcome = await_job(&manager(), unpack);
    assert_left_out(&outcome, &archive, &[("a/b", "../../outside")]);
    let mut files = files_below(&chosen);
    files.sort();
    assert_eq!(files, [Path::new("a/b/c"), Path::new("last")]);
}

/// 7-Zip makes the links and junctions of Windows elsewhere too, also those
/// that lead out: lcmd does it instead.
#[test]
fn links_of_windows_in_a_7z_archive_are_treated_as_links() {
    if !have("7z") {
        return;
    }
    let place = Place::new();
    let archive = place.path("a.7z");
    seven_zip(
        &archive,
        &[
            windows_link("folder/good", "..\\last"),
            windows_link("climb", "..\\outside"),
            item("climb/file", "beneath"),
            windows_link("drive", "\\??\\C:\\x"),
            junction("junction", "\\??\\C:\\Windows"),
            wsl_link("wsl", "/etc/passwd"),
            wsl_link("wsl-good", "last"),
            item("last", "last"),
        ],
    );
    assert_left_out(
        &place.unpack(&archive),
        &archive,
        &[
            ("climb", "../outside"),
            ("drive", "C:/x"),
            ("junction", "C:/Windows"),
            ("wsl", "/etc/passwd"),
        ],
    );
    assert_eq!(place.data(), ["beneath", "last"]);
    let out = place.path("out");
    assert_eq!(target_of(&out.join("folder/good")), Path::new("../last"));
    assert_eq!(target_of(&out.join("wsl-good")), Path::new("last"));
    assert_eq!(links_below(&out).len(), 2);
    place.assert_untouched();
}

/// A `\` belongs to the name: 7-Zip is told to leave out such a link too.
#[test]
fn a_link_with_a_backslash_in_its_name_is_never_made_by_the_tool() {
    if !have("7z") {
        return;
    }
    let place = Place::new();
    let archive = place.path("a.7z");
    seven_zip(
        &archive,
        &[
            item_link("x\\y", "../outside"),
            item_folder("d"),
            item("d/file", "data"),
            item("last", "last"),
        ],
    );
    assert_left_out(&place.unpack(&archive), &archive, &[("x\\y", "../outside")]);
    assert_eq!(place.data(), ["data", "last"]);
    assert_eq!(links_below(&place.path("out")), [] as [PathBuf; 0]);
    place.assert_untouched();
}

#[test]
fn links_are_not_created_through_links_in_the_destination() {
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = tree(root.path());
    tool("7z", &source, &["a", "-snl", "../links.7z", "a", "b"]);
    let outside = root.path().join("outside");
    let target = root.path().join("out");
    fs::create_dir(&outside).unwrap();
    fs::create_dir(&target).unwrap();
    symlink(&outside, target.join("a")).unwrap();
    let mut unpack = Unpack::new(root.path().join("links.7z"), &target);
    unpack.conflict_policy = ConflictPolicy::Overwrite;
    let outcome = await_job(&manager(), unpack);
    assert!(!matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn the_listing_tells_every_kind_of_link() {
    let entries = parse_external_listing(
        "----------\n\
         Path = 7z\nSize = 9\nModified = 2020-09-13 12:26:40.5\nAttributes = A lrwxrwxrwx\n\n\
         Path = rar\nSize = 0\nAttributes = lrwxrwxrwx\nSymbolic Link = ../a = b\n\n\
         Path = hard\nSize = 0\nAttributes = -rw-r--r--\nSymbolic Link = \nHard Link = 7z\n\n\
         Path = empty\nSize = 0\nAttributes = lrwxrwxrwx\n\n\
         Path = back\\slash\nSize = 9\nAttributes = lrwxrwxrwx\n\n\
         Path = junction\nSize = 9\nAttributes = DAL\n\n\
         Path = file\nSize = 9\nAttributes = A -rw-r--r--\n"
            .as_bytes(),
        Path::new("a.7z"),
        Path::new("list.txt"),
        &crate::CancelToken::default(),
    )
    .unwrap();
    let links: Vec<_> = entries.iter().map(|entry| entry.link.clone()).collect();
    assert_eq!(
        links,
        [
            Some(StoredLink::Data),
            Some(StoredLink::Listed("../a = b".into())),
            Some(StoredLink::Hard("7z".into())),
            Some(StoredLink::Missing),
            Some(StoredLink::Data),
            Some(StoredLink::Reparse),
            None,
        ]
    );
    let odd: Vec<_> = entries.iter().map(|entry| entry.odd_name).collect();
    assert_eq!(odd, [false; 7]);
    assert_eq!(
        entries[0].modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_600_000_000))
    );
}

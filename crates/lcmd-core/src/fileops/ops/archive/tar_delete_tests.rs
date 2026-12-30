//! Deleting members of TAR archives: what stays keeps its bytes, hard links to
//! what goes keep their content, and what could not be kept is refused.
use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use tar::EntryType::{Block, Directory, Fifo, Link, Regular, Symlink};

use crate::jobs::Outcome;
use crate::location::ArchivePath;
use crate::tar_headers::Extensions;
use crate::vfs::ArchiveVfs;
use crate::vfs::archive::Codec;
use crate::{CancelToken, EntryKind, Location, Vfs};

use super::tar_replace_tests::{browsed, compress, has_gnu_tar, run_tar, stream};
use super::tests::{await_job, manager, tar_entry_bytes, tar_with};
use super::{AddToArchive, DeleteFromZip};

const CODECS: [(Codec, &str); 5] = [
    (Codec::None, "x.tar"),
    (Codec::Gzip, "x.tar.gz"),
    (Codec::Bzip2, "x.tar.bz2"),
    (Codec::Xz, "x.tar.xz"),
    (Codec::Zstd, "x.tar.zst"),
];

fn delete(archive: &Path, members: &[&str]) -> Outcome {
    let members = members.iter().map(PathBuf::from).collect();
    await_job(&manager(), DeleteFromZip::new(archive, members))
}

/// The members of a TAR stream: the name of each, and all its bytes with its
/// extension headers and padding. A global header is one of its own, without a
/// name.
fn pieces(stream: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = tar::Archive::new(stream);
    let mut extensions = Extensions::default();
    let (mut found, mut begin) = (Vec::new(), None);
    for entry in archive.entries().unwrap().raw(true) {
        let mut entry = entry.unwrap();
        let at = usize::try_from(entry.raw_header_position()).unwrap();
        let size = usize::try_from(entry.size()).unwrap();
        let end = at + 512 + size.next_multiple_of(512);
        let global = entry.header().entry_type().is_pax_global_extensions();
        if extensions.absorb(&mut entry).unwrap() {
            if global {
                assert_eq!(begin, None, "a global header between a member's own");
                found.push((String::new(), stream[at..end].to_vec()));
            } else {
                begin.get_or_insert(at);
            }
            continue;
        }
        let name = extensions.resolve(&entry).unwrap().path;
        let bytes = stream[begin.take().unwrap_or(at)..end].to_vec();
        found.push((String::from_utf8_lossy(&name).into_owned(), bytes));
    }
    found
}

/// `after` holds the members of `before` but the ones called `gone`, each byte
/// for byte, and the end marker.
fn assert_only_removed(before: &[u8], after: &[u8], gone: &[&str]) {
    let mut expected: Vec<u8> = pieces(before)
        .into_iter()
        .filter(|(name, _)| !gone.contains(&name.as_str()))
        .flat_map(|(_, bytes)| bytes)
        .collect();
    expected.extend([0; 1024]);
    assert!(after == expected, "members that stay changed");
}

fn long(name: &str) -> String {
    format!("folder/{}", name.repeat(150))
}

/// Every kind of member, with names in every kind of header.
fn varied_tar() -> Vec<u8> {
    tar_with(|builder| {
        let mut global = tar::Header::new_ustar();
        global.set_entry_type(tar::EntryType::XGlobalHeader);
        let record = b"17 comment=first\n";
        global.set_size(record.len() as u64);
        global.set_cksum();
        builder.append(&global, &record[..]).unwrap();
        tar_entry_bytes(builder, "a", Regular, 0o4755, None, b"old copy");
        tar_entry_bytes(builder, "folder/", Directory, 0o1777, None, b"");
        for name in ["n", "o"] {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o640);
            header.set_uid(4_000_000_000);
            header.set_mtime(1_600_000_000);
            header.set_size(4);
            builder
                .append_data(&mut header, long(name), &b"long"[..])
                .unwrap();
        }
        builder.append(&global, &record[..]).unwrap();
        for name in ["p", "q"] {
            let path = long(name);
            builder
                .append_pax_extensions([
                    ("path", path.as_bytes()),
                    ("mtime", b"1700000000.123456789"),
                    ("SCHILY.xattr.user.note", b"kept"),
                ])
                .unwrap();
            tar_entry_bytes(builder, "short", Regular, 0o600, None, &[b'p'; 700]);
        }
        tar_entry_bytes(builder, "implied/deep/one", Regular, 0o644, None, b"1");
        tar_entry_bytes(builder, "implied/two", Regular, 0o644, None, b"2");
        tar_entry_bytes(builder, "disk", Block, 0o660, None, b"");
        tar_entry_bytes(builder, "pipe", Fifo, 0o622, None, b"");
        tar_entry_bytes(builder, "link", Symlink, 0o777, Some("a"), b"");
        tar_entry_bytes(builder, "a", Regular, 0o600, None, b"new copy");
        tar_entry_bytes(builder, "./a", Regular, 0o600, None, b"newest copy");
        tar_entry_bytes(builder, "ab", Regular, 0o600, None, b"not a");
        // Nothing follows this one.
        builder.append(&global, &record[..]).unwrap();
    })
}

#[test]
fn what_stays_keeps_its_bytes() {
    let before = varied_tar();
    let root = tempfile::tempdir().unwrap();
    let (n, p) = (long("n"), long("p"));
    for (codec, file) in CODECS {
        let archive = root.path().join(file);
        for (members, gone) in [
            // All copies of it.
            (&["a"][..], &["a", "./a"][..]),
            (&[&n], &[&n]),
            (&[&p], &[&p]),
            (&["disk", "link"], &["disk", "link"]),
            (&["implied/deep/one"], &["implied/deep/one"]),
            // A folder without a member of its own, and one with.
            (&["implied"], &["implied/deep/one", "implied/two"]),
            (&["folder"], &["folder/", &n, &long("o"), &p, &long("q")]),
        ] {
            fs::write(&archive, compress(codec, &before)).unwrap();
            assert_eq!(delete(&archive, members), Outcome::Ok, "{file} {members:?}");
            assert_only_removed(&before, &stream(codec, &archive), gone);
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1, "leftovers");
        fs::remove_file(&archive).unwrap();
    }
}

#[test]
fn an_archive_without_the_member_is_not_written() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("x.tar");
    let before = [varied_tar(), vec![0; 4096]].concat();
    fs::write(&archive, &before).unwrap();
    assert_eq!(delete(&archive, &["gone before"]), Outcome::Ok);
    assert!(fs::read(&archive).unwrap() == before);
}

#[test]
fn an_archive_can_lose_all_its_members() {
    let root = tempfile::tempdir().unwrap();
    for (codec, file) in CODECS {
        let archive = root.path().join(file);
        let tar = tar_with(|builder| {
            tar_entry_bytes(builder, "d/", Directory, 0o755, None, b"");
            tar_entry_bytes(builder, "d/a", Regular, 0o644, None, b"a");
        });
        fs::write(&archive, compress(codec, &tar)).unwrap();
        assert_eq!(delete(&archive, &["d"]), Outcome::Ok);
        assert_eq!(stream(codec, &archive), [0; 1024]);
        assert_eq!(listing(&archive), BTreeMap::new());
    }
}

/// What the archive browser shows: each path, and the content of files.
fn listing(archive: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let vfs = ArchiveVfs::default();
    let mut found = BTreeMap::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let at = |inner: PathBuf| Location::Archive {
            container: Box::new(Location::local(archive)),
            inner: ArchivePath(inner),
        };
        let mut entries = Vec::new();
        vfs.read_dir(&at(folder.clone()), &CancelToken::default(), &mut |part| {
            entries.extend(part);
        })
        .unwrap();
        for entry in entries {
            let path = folder.join(&entry.name);
            let content = (entry.kind == EntryKind::File).then(|| {
                let mut data = Vec::new();
                vfs.open_read(&at(path.clone()))
                    .unwrap()
                    .read_to_end(&mut data)
                    .unwrap();
                data
            });
            if entry.kind == EntryKind::Dir {
                folders.push(path.clone());
            }
            found.insert(path, content);
        }
    }
    found
}

const DATA: &[u8] = b"shared content";

/// A file `a` with hard links in every form a TAR stores them.
fn linked_tar(header: fn() -> tar::Header) -> Vec<u8> {
    tar_with(|builder| {
        let mut add = |name: &str, target: Option<&str>, data: &[u8], mode| {
            let mut header = header();
            header.set_entry_type(if target.is_some() { Link } else { Regular });
            header.set_path(name).unwrap();
            if let Some(target) = target {
                header.set_link_name(target).unwrap();
            }
            header.set_mode(mode);
            header.set_mtime(1_700_000_000);
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder.append(&header, data).unwrap();
        };
        add("early", Some("a"), b"", 0o644);
        add("a", None, DATA, 0o751);
        add("other", None, b"other", 0o644);
        add("first", Some("./a"), b"", 0o644);
        add("chain", Some("first"), b"", 0o644);
        add("sub/second", Some("a"), b"", 0o644);
        add("last", Some("a"), b"", 0o644);
    })
}

#[test]
fn hard_links_keep_the_content_of_a_deleted_member() {
    let root = tempfile::tempdir().unwrap();
    for new in [
        tar::Header::new_gnu,
        tar::Header::new_ustar,
        tar::Header::new_old,
    ] {
        let before = linked_tar(new);
        for (codec, file) in CODECS {
            let archive = root.path().join(file);
            for gone in [
                &["a"][..],
                &["first"],
                &["a", "first"],
                &["a", "first", "chain"],
                &["a", "first", "chain", "sub"],
                &["a", "first", "chain", "sub", "last"],
            ] {
                fs::write(&archive, compress(codec, &before)).unwrap();
                let mut expected = listing(&archive);
                expected.retain(|path, _| !gone.iter().any(|gone| path.starts_with(gone)));
                assert_eq!(delete(&archive, gone), Outcome::Ok, "{gone:?}");
                assert_eq!(listing(&archive), expected, "{gone:?}");
                let after = stream(codec, &archive);
                let stored = after
                    .windows(DATA.len())
                    .filter(|bytes| *bytes == DATA)
                    .count();
                let left = expected
                    .values()
                    .filter(|content| content.as_deref() == Some(DATA))
                    .count();
                assert_eq!(stored, left.min(1), "{gone:?}: stored once");
            }
            // The mode and time are those of the file.
            fs::write(&archive, compress(codec, &before)).unwrap();
            assert_eq!(delete(&archive, &["a"]), Outcome::Ok);
            let after = stream(codec, &archive);
            let mut tar = tar::Archive::new(&after[..]);
            let modes: Vec<_> = tar
                .entries()
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let header = entry.header();
                    (
                        entry.path().unwrap().to_string_lossy().into_owned(),
                        header.entry_type(),
                        header.mode().unwrap(),
                        entry.link_name().unwrap().map(std::borrow::Cow::into_owned),
                    )
                })
                .collect();
            let link = |name: &str, target: &str| {
                (name.to_owned(), Link, 0o644, Some(PathBuf::from(target)))
            };
            assert_eq!(
                modes,
                [
                    link("early", "a"),
                    ("other".to_owned(), Regular, 0o644, None),
                    ("first".to_owned(), Regular, 0o751, None),
                    link("chain", "first"),
                    link("sub/second", "first"),
                    link("last", "first"),
                ]
            );
        }
    }
}

/// A link must not end up at another copy of the name it led to, nor lead to
/// itself.
#[test]
fn links_follow_the_data_and_not_the_name() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("x.tar");
    let tar = tar_with(|builder| {
        let file = |builder: &mut _, name: &str, data: &[u8]| {
            tar_entry_bytes(builder, name, Regular, 0o644, None, data);
        };
        let link = |builder: &mut _, name: &str, target: &str| {
            tar_entry_bytes(builder, name, Link, 0o644, Some(target), b"");
        };
        file(builder, "a", b"one");
        link(builder, "b", "a");
        file(builder, "b", b"two");
        link(builder, "c", "a");
        file(builder, "kept", b"three");
        link(builder, "gone", "kept");
        file(builder, "kept", b"four");
        link(builder, "d", "gone");
        link(builder, "e", "d");
        link(builder, "again", "a");
        link(builder, "again", "a");
        file(builder, "a", b"five");
        link(builder, "f", "a");
        tar_entry_bytes(builder, "s", Symlink, 0o777, Some("kept"), b"");
        link(builder, "t", "s");
    });
    fs::write(&archive, &tar).unwrap();
    let mut expected = listing(&archive);
    for (name, content) in [
        ("c", "one"),
        ("d", "three"),
        ("again", "one"),
        ("f", "five"),
    ] {
        assert_eq!(
            expected[Path::new(name)].as_deref(),
            Some(content.as_bytes())
        );
    }
    expected.retain(|path, _| {
        !["a", "gone", "s"]
            .iter()
            .any(|gone| path == Path::new(gone))
    });
    assert_eq!(delete(&archive, &["a", "gone", "s"]), Outcome::Ok);
    let found = listing(&archive);
    for name in ["b", "c", "kept", "d", "e", "again", "f"] {
        assert_eq!(
            found.get(Path::new(name)),
            expected.get(Path::new(name)),
            "{name}"
        );
    }
    let after = fs::read(&archive).unwrap();
    let mut tar = tar::Archive::new(&after[..]);
    let last = tar.entries().unwrap().last().unwrap().unwrap();
    assert_eq!(last.header().entry_type(), Symlink);
    assert_eq!(last.path().unwrap(), Path::new("t"));
    assert_eq!(last.link_name().unwrap().unwrap(), Path::new("kept"));
}

#[test]
fn names_too_long_for_the_header_are_kept_in_links() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("x.tar");
    let (file, first, second) = (long("f"), long("g"), long("h"));
    for posix in [false, true] {
        let tar = tar_with(|builder| {
            for (name, target) in [(&file, None), (&first, Some(&file)), (&second, Some(&file))] {
                let data = if target.is_some() { &b""[..] } else { DATA };
                let mut header = tar::Header::new_ustar();
                if posix {
                    let mut records = vec![("path", name.as_bytes()), ("mtime", b"1700000000.5")];
                    records.extend(target.map(|target| ("linkpath", target.as_bytes())));
                    builder.append_pax_extensions(records).unwrap();
                    header.set_path("cut").unwrap();
                } else {
                    header = tar::Header::new_gnu();
                }
                header.set_mode(0o644);
                header.set_size(data.len() as u64);
                header.set_entry_type(if target.is_some() { Link } else { Regular });
                if posix {
                    if target.is_some() {
                        header.set_link_name("cut").unwrap();
                    }
                    header.set_cksum();
                    builder.append(&header, data).unwrap();
                } else if let Some(target) = target {
                    builder.append_link(&mut header, name, target).unwrap();
                } else {
                    builder.append_data(&mut header, name, data).unwrap();
                }
            }
        });
        fs::write(&archive, &tar).unwrap();
        assert_eq!(delete(&archive, &[&file]), Outcome::Ok, "posix {posix}");
        for name in [&first, &second] {
            assert_eq!(browsed(&archive, name).as_deref(), Some(DATA), "{posix}");
        }
        let after = fs::read(&archive).unwrap();
        let text = String::from_utf8_lossy(&after);
        assert!(!text.contains(&"f".repeat(90)), "the old name is left");
        assert_eq!(text.contains("mtime=1700000000.5"), posix);
        if has_gnu_tar() {
            let out = root.path().join(format!("out-{posix}"));
            fs::create_dir(&out).unwrap();
            run_tar(&["-xf", archive.to_str().unwrap()], &out);
            assert_eq!(fs::read(out.join(&second)).unwrap(), DATA);
        }
    }
}

/// Runs F8 on `bytes`, which must fail and leave them; what it says.
fn refused(archive: &Path, bytes: &[u8]) -> String {
    fs::write(archive, bytes).unwrap();
    let outcome = delete(archive, &["a"]);
    let Outcome::Failed(error) = outcome else {
        panic!("not refused: {outcome:?}");
    };
    assert!(fs::read(archive).unwrap() == bytes, "changed");
    let folder = archive.parent().unwrap();
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1, "leftovers");
    error.to_string()
}

#[test]
fn data_behind_the_archive_is_never_lost() {
    let tar = varied_tar();
    let second = tar_with(|builder| {
        tar_entry_bytes(builder, "hidden", Regular, 0o644, None, b"x");
    });
    let root = tempfile::tempdir().unwrap();
    for (codec, file) in CODECS {
        let archive = root.path().join(file);
        let whole = compress(codec, &tar);
        for (what, bytes) in [
            (
                "archive",
                [whole.clone(), compress(codec, &second)].concat(),
            ),
            ("signature", [&whole[..], b"-----BEGIN"].concat()),
        ] {
            let error = refused(&archive, &bytes);
            assert!(error.contains("other data follows"), "{what}: {error}");
        }
        // Zeros are no data, and several streams are one archive.
        for bytes in [
            [&whole[..], &[0; 1024]].concat(),
            [compress(codec, &tar[..5000]), compress(codec, &tar[5000..])].concat(),
        ] {
            fs::write(&archive, bytes).unwrap();
            assert_eq!(delete(&archive, &["a"]), Outcome::Ok);
            assert_only_removed(&tar, &stream(codec, &archive), &["a", "./a"]);
        }
        fs::remove_file(&archive).unwrap();
    }
}

#[test]
fn a_damaged_archive_stays_as_it_is() {
    let tar = varied_tar();
    let root = tempfile::tempdir().unwrap();
    for (codec, file) in CODECS {
        let archive = root.path().join(file);
        let whole = compress(codec, &tar);
        // Cut within the headers and data of the plain archive, at the end of a
        // compressed one.
        let end = if codec == Codec::None {
            whole.len() - 1024 - 512
        } else {
            whole.len()
        };
        for cut in [end / 2 + 100, end - 1] {
            refused(&archive, &whole[..cut]);
        }
        fs::remove_file(&archive).unwrap();
    }
}

/// A sparse file whose map goes on in blocks behind its header and whose data
/// ends with zeros: these look like the end of the archive.
fn many_pieces() -> Vec<u8> {
    let mut data = vec![b's'; 2048];
    data[1024..].fill(0);
    tar_with(|builder| {
        tar_entry_bytes(builder, "a", Regular, 0o644, None, b"a");
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::GNUSparse);
        header.set_path("sparse").unwrap();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.as_gnu_mut().unwrap().set_real_size(1 << 20);
        header.as_gnu_mut().unwrap().set_is_extended(true);
        header.set_cksum();
        // The block of the map, then the data.
        let rest = [&[b'1'; 512][..], &data].concat();
        builder.append(&header, &rest[..]).unwrap();
        tar_entry_bytes(builder, "behind", Regular, 0o644, None, b"behind");
    })
}

#[test]
fn nothing_behind_a_sparse_file_in_many_pieces_is_lost() {
    let root = tempfile::tempdir().unwrap();
    let bytes = many_pieces();
    let error = refused(&root.path().join("x.tar"), &bytes);
    assert!(error.contains("sparse"), "{error}");
    let source = tempfile::tempdir().unwrap();
    let new = source.path().join("new");
    fs::write(&new, b"new").unwrap();
    let archive = root.path().join("x.tar");
    let outcome = await_job(
        &manager(),
        AddToArchive::new(&archive, vec![Location::local(new)], PathBuf::new()),
    );
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert!(fs::read(&archive).unwrap() == bytes, "changed by adding");
}

#[test]
fn other_archives_stay_refused() {
    let root = tempfile::tempdir().unwrap();
    let volume = root.path().join("x.tar.001");
    fs::write(&volume, varied_tar()).unwrap();
    let outcome = delete(&volume, &["a"]);
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert!(fs::read(&volume).unwrap() == varied_tar());
}

/// The listing of GNU tar with owners, times and link targets.
#[cfg(target_os = "linux")]
fn gnu_listing(archive: &Path) -> Vec<String> {
    let arguments = [
        "--full-time",
        "--numeric-owner",
        "-tvf",
        archive.to_str().unwrap(),
    ];
    run_tar(&arguments, Path::new("/"))
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Archives of GNU tar in its formats, with GNU tar as the judge: what stays is
/// what its own `--delete` leaves, and links unpack with their content.
#[cfg(target_os = "linux")]
#[test]
fn gnu_tar_agrees_about_what_stays() {
    use super::Unpack;
    use crate::jobs::ConflictPolicy;
    use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
    if !has_gnu_tar() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let files = root.path().join("files");
    fs::create_dir_all(files.join("d/e")).unwrap();
    let n = "n".repeat(120);
    for (name, data) in [("a", DATA), ("d/one", b"1"), ("d/e/two", b"2"), (&n, b"n")] {
        fs::write(files.join(name), data).unwrap();
    }
    fs::set_permissions(files.join("a"), fs::Permissions::from_mode(0o741)).unwrap();
    std::os::unix::fs::symlink("a", files.join("symbolic")).unwrap();
    let sparse = fs::File::create(files.join("s")).unwrap();
    sparse.set_len(1 << 20).unwrap();
    sparse.write_all_at(DATA, 512 << 10).unwrap();
    drop(sparse);
    let holes = fs::read(files.join("s")).unwrap();
    let last = "z".repeat(130);
    for (link, target) in [("b", "a"), ("c", "a"), (&last, "a"), ("t", "s")] {
        fs::hard_link(files.join(target), files.join(link)).unwrap();
    }
    for format in ["gnu", "oldgnu", "posix", "ustar"] {
        let format_option = format!("--format={format}");
        let mut names = vec!["a", "b", "c", "d", "symbolic", &n, &last];
        let mut arguments = vec!["-cf", "../x.tar", &format_option];
        if format.ends_with("gnu") {
            arguments.push("-S");
            names.extend(["s", "t"]);
        }
        if format == "ustar" {
            // Its names have at most 100 bytes after the last slash.
            names.retain(|name| name.len() < 100);
        }
        arguments.extend(&names);
        run_tar(&arguments, &files);
        let archive = root.path().join("x.tar");
        let original = fs::read(&archive).unwrap();

        // Without links to it GNU tar deletes the same (in archives with its
        // usual block size; in others it writes members twice).
        for gone in ["d", "d/one", "symbolic", "c"] {
            fs::write(&archive, &original).unwrap();
            assert_eq!(delete(&archive, &[gone]), Outcome::Ok, "{format} {gone}");
            let theirs = root.path().join("theirs.tar");
            fs::write(&theirs, &original).unwrap();
            run_tar(
                &["--delete", "-f", theirs.to_str().unwrap(), gone],
                root.path(),
            );
            let cut = |path: &Path| {
                let mut bytes = fs::read(path).unwrap();
                let end = bytes.iter().rposition(|&byte| byte != 0).unwrap();
                bytes.truncate(end + 1);
                bytes
            };
            assert!(cut(&archive) == cut(&theirs), "{format} {gone}");
            assert_eq!(gnu_listing(&archive), gnu_listing(&theirs));
        }

        // The files other names lead to.
        fs::write(&archive, &original).unwrap();
        let before = gnu_listing(&archive);
        let gone: &[&str] = if names.contains(&"s") {
            &["a", "s"]
        } else {
            &["a"]
        };
        assert_eq!(delete(&archive, gone), Outcome::Ok, "{format}");
        let after = gnu_listing(&archive);
        assert_eq!(after.len(), before.len() - gone.len(), "{format}");
        let out = root.path().join(format);
        fs::create_dir(&out).unwrap();
        run_tar(&["-xpf", archive.to_str().unwrap()], &out);
        let original_file = fs::metadata(files.join("a")).unwrap();
        let first = fs::metadata(out.join("b")).unwrap();
        assert_eq!(first.permissions().mode() & 0o777, 0o741);
        assert_eq!(first.mtime(), original_file.mtime());
        for name in names.iter().filter(|name| !gone.contains(name)) {
            let path = out.join(name);
            match *name {
                "d" => assert_eq!(fs::read(path.join("e/two")).unwrap(), b"2"),
                "t" => assert!(fs::read(&path).unwrap() == holes),
                "symbolic" => assert_eq!(fs::read_link(&path).unwrap(), Path::new("a")),
                name if name == n => assert_eq!(fs::read(&path).unwrap(), b"n"),
                _ => {
                    assert_eq!(fs::read(&path).unwrap(), DATA, "{format} {name}");
                    assert_eq!(fs::metadata(&path).unwrap().ino(), first.ino(), "{name}");
                }
            }
        }
        assert!(gone.iter().all(|name| !out.join(name).exists()));
        let ours = root.path().join(format!("{format}-unpacked"));
        await_job(
            &manager(),
            Unpack::new(&archive, &ours).with_conflict_policy(ConflictPolicy::Skip),
        );
        assert_eq!(fs::read(ours.join("c")).unwrap(), DATA);
    }
}

#[derive(Clone, Debug)]
enum Made {
    File(usize),
    Link(usize, usize),
    Folder(usize),
    Symbolic(usize),
}

/// Few names, so that they meet: also as folders of each other.
const NAMES: [&str; 7] = ["a", "b", "./b", "d/a", "d/b", "d/c/a", "/a"];

fn made() -> impl Strategy<Value = Made> {
    let name = 0..NAMES.len();
    prop_oneof![
        3 => name.clone().prop_map(Made::File),
        4 => (name.clone(), name.clone()).prop_map(|(name, target)| Made::Link(name, target)),
        1 => name.clone().prop_map(Made::Folder),
        1 => name.prop_map(Made::Symbolic),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Whatever is linked to whatever: what was not deleted is there with its
    /// content, or the archive is as it was.
    #[test]
    fn everything_not_deleted_keeps_its_content(
        members in proptest::collection::vec(made(), 1..14),
        gone in proptest::collection::vec(0..5_usize, 1..3),
    ) {
        let tar = tar_with(|builder| {
            for (number, member) in members.iter().enumerate() {
                let data = format!("data {number}");
                let (name, kind, link, data) = match member {
                    Made::File(name) => (name, Regular, None, data.as_str()),
                    Made::Link(name, target) => (name, Link, Some(NAMES[*target]), ""),
                    Made::Folder(name) => (name, Directory, None, ""),
                    Made::Symbolic(name) => (name, Symlink, Some("nowhere"), ""),
                };
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(kind);
                let name = NAMES[*name].as_bytes();
                header.as_old_mut().name[..name.len()].copy_from_slice(name);
                if let Some(link) = link {
                    header.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
                }
                header.set_mode(0o644);
                header.set_mtime(number as u64);
                header.set_size(data.len() as u64);
                header.set_cksum();
                builder.append(&header, data.as_bytes()).unwrap();
            }
        });
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("x.tar");
        fs::write(&archive, &tar).unwrap();
        let before = listing(&archive);
        let gone: Vec<_> = gone.iter().map(|index| ["a", "b", "d", "d/a", "d/c"][*index]).collect();
        let outcome = delete(&archive, &gone);
        if outcome != Outcome::Ok {
            prop_assert!(fs::read(&archive).unwrap() == tar, "{outcome:?}");
            // Only names that hide each other may make it give up.
            prop_assert!(members.iter().any(|member| matches!(
                member,
                Made::File(6) | Made::Link(6, _) | Made::Link(_, 6) | Made::Folder(_) | Made::Symbolic(6)
            )), "{outcome:?}");
            return Ok(());
        }
        let contents = |listing: &BTreeMap<PathBuf, Option<Vec<u8>>>| {
            let mut files: Vec<_> = listing
                .iter()
                .filter(|(path, _)| !gone.iter().any(|gone| path.starts_with(gone)))
                .filter_map(|(_, content)| content.clone())
                .collect();
            files.sort();
            files
        };
        let after = listing(&archive);
        // A name that was shown with a number may have got its own back.
        let numbered = before.keys().any(|path| path.to_string_lossy().contains(" ("));
        if !numbered {
            prop_assert_eq!(contents(&before), contents(&after));
            for (path, content) in &after {
                prop_assert_eq!(before.get(path), Some(content), "{:?}", path);
                prop_assert!(!gone.iter().any(|gone| path.starts_with(gone)));
            }
        }
    }
}

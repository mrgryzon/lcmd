//! Adding a file to a TAR archive under the name of a member hard links name:
//! the old member stays where it is and the new one follows at the end (the
//! last copy is the one shown and extracted), so every link keeps the old
//! content in the archive browser, in Unpack and in GNU tar.
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::jobs::{ConflictPolicy, Outcome};
use crate::location::ArchivePath;
use crate::vfs::ArchiveVfs;
use crate::vfs::archive::Codec;
use crate::{EntryKind, Location, Vfs};

use super::tests::{await_job, manager, skipped_of, tar_entry_bytes, tar_with};
use super::{AddToArchive, Unpack};

const OLD: &[u8] = b"old content";
const NEW: &[u8] = b"new content, longer";

pub(super) fn compress(codec: Codec, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    match codec {
        Codec::None => out.extend_from_slice(data),
        Codec::Gzip => {
            let mut encoder = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
            encoder.write_all(data).unwrap();
            encoder.finish().unwrap();
        }
        Codec::Bzip2 => {
            let mut encoder = bzip2::write::BzEncoder::new(&mut out, bzip2::Compression::fast());
            encoder.write_all(data).unwrap();
            encoder.finish().unwrap();
        }
        Codec::Xz => {
            let mut encoder = liblzma::write::XzEncoder::new(&mut out, 0);
            encoder.write_all(data).unwrap();
            encoder.finish().unwrap();
        }
        Codec::Zstd => out = zstd::encode_all(data, 1).unwrap(),
    }
    out
}

/// The TAR stream of the archive file `path`.
pub(super) fn stream(codec: Codec, path: &Path) -> Vec<u8> {
    let mut data = Vec::new();
    codec
        .decoder(Box::new(fs::File::open(path).unwrap()))
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    data
}

/// Adds the `files` (name, content) to the root of `archive`.
pub(super) fn add(archive: &Path, files: &[(&str, &[u8])]) {
    let sources = tempfile::tempdir().unwrap();
    let locations = files
        .iter()
        .map(|(name, content)| {
            let path = sources.path().join(name);
            fs::write(&path, content).unwrap();
            Location::local(path)
        })
        .collect();
    assert_eq!(
        await_job(
            &manager(),
            AddToArchive::new(archive, locations, PathBuf::new())
                .with_conflict_policy(ConflictPolicy::Overwrite)
        ),
        Outcome::Ok
    );
}

/// `after` is `before` without the two zero blocks that end it, byte for byte,
/// and then the members `added`.
pub(super) fn assert_only_appended(before: &[u8], after: &[u8], added: &[&str]) {
    let kept = before
        .strip_suffix(&[0; 1024])
        .expect("an archive ends with two zero blocks");
    assert!(after.starts_with(kept), "the old members changed");
    let mut rest = tar::Archive::new(&after[kept.len()..]);
    let names: Vec<_> = rest
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().into_owned())
        .collect();
    assert_eq!(names, added.iter().map(PathBuf::from).collect::<Vec<_>>());
}

/// What the archive browser reads for the member `name`; `None` when it is
/// not a file.
pub(super) fn browsed(archive: &Path, name: &str) -> Option<Vec<u8>> {
    let vfs = ArchiveVfs::default();
    let location = Location::Archive {
        container: Box::new(Location::local(archive)),
        inner: ArchivePath(name.into()),
    };
    if vfs.stat(&location).unwrap().kind != EntryKind::File {
        return None;
    }
    let mut data = Vec::new();
    vfs.open_read(&location)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    Some(data)
}

pub(super) fn has_gnu_tar() -> bool {
    Command::new("tar")
        .arg("--version")
        .output()
        .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("GNU tar"))
}

pub(super) fn run_tar(arguments: &[&str], folder: &Path) -> String {
    let output = Command::new("tar")
        .args(arguments)
        .current_dir(folder)
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Links to a member (`a`, and one with a long name) in every form a TAR
/// stores them, and links that never led to it.
fn linked_tar(long: &str) -> Vec<u8> {
    use tar::EntryType::{Link, Regular};
    tar_with(|builder| {
        let link = |builder: &mut _, name: &str, target: &str| {
            tar_entry_bytes(builder, name, Link, 0o640, Some(target), b"");
        };
        link(builder, "early", "a");
        tar_entry_bytes(builder, "a", Regular, 0o640, None, OLD);
        link(builder, "first", "a");
        link(builder, "chain", "first");
        link(builder, "dotted", "./a");
        link(builder, "sub/deep", ".//a");
        link(builder, "replaced", "a");
        link(builder, "after_replaced", "replaced");
        link(builder, "missing", "nowhere");
        // A PAX `linkpath` goes before the name in the header.
        builder
            .append_pax_extensions([("linkpath", &b"a"[..])])
            .unwrap();
        link(builder, "pax", "nowhere");
        // GNU long names and long link targets.
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o640);
        header.set_size(OLD.len() as u64);
        builder.append_data(&mut header, long, OLD).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(Link);
        header.set_mode(0o640);
        header.set_size(0);
        builder.append_link(&mut header, "gnu_long", long).unwrap();
        tar_entry_bytes(builder, "other", Regular, 0o600, None, b"other");
    })
}

#[test]
fn hard_links_keep_the_content_of_a_replaced_tar_member() {
    let long = "n".repeat(150);
    let links = [
        "first",
        "chain",
        "dotted",
        "sub/deep",
        "after_replaced",
        "pax",
        "gnu_long",
    ];
    let replaced = ["a", "replaced", &long];
    let before = linked_tar(&long);
    let root = tempfile::tempdir().unwrap();
    for (codec, name) in [
        (Codec::None, "x.tar"),
        (Codec::Gzip, "x.tar.gz"),
        (Codec::Bzip2, "x.tar.bz2"),
        (Codec::Xz, "x.tar.xz"),
        (Codec::Zstd, "x.tar.zst"),
    ] {
        let archive = root.path().join(name);
        fs::write(&archive, compress(codec, &before)).unwrap();
        // Twice: replacing a member again leaves the links alone too.
        add(&archive, &replaced.map(|name| (name, &b"between"[..])));
        let between = stream(codec, &archive);
        assert_only_appended(&before, &between, &replaced);
        add(&archive, &replaced.map(|name| (name, NEW)));
        assert_only_appended(&between, &stream(codec, &archive), &replaced);

        for link in links {
            assert_eq!(browsed(&archive, link).as_deref(), Some(OLD), "{link}");
        }
        for member in replaced {
            assert_eq!(browsed(&archive, member).as_deref(), Some(NEW), "{member}");
        }
        assert_eq!(browsed(&archive, "other").as_deref(), Some(&b"other"[..]));
        // Links to nothing stored before them stay links to nothing: they do
        // not get the new content.
        assert_eq!(browsed(&archive, "early"), None);
        assert_eq!(browsed(&archive, "missing"), None);

        let target = root.path().join(format!("{name}-out"));
        let skipped = skipped_of(await_job(
            &manager(),
            Unpack::new(&archive, &target).with_conflict_policy(ConflictPolicy::Overwrite),
        ));
        assert_eq!(
            skipped,
            ["early", "missing"].map(|name| Location::local(target.join(name)))
        );
        assert_unpacked(&target, &links, &replaced);
    }

    if has_gnu_tar() {
        let listing = run_tar(&["-tvf", "x.tar"], root.path());
        assert!(listing.contains("first link to a\n"), "{listing}");
        fs::create_dir(root.path().join("gnu")).unwrap();
        // GNU tar fails on the two links to nothing, as it did before.
        run_tar(
            &[
                "-xf",
                "x.tar",
                "-C",
                "gnu",
                "--exclude=early",
                "--exclude=missing",
            ],
            root.path(),
        );
        assert_unpacked(&root.path().join("gnu"), &links, &replaced);
    }
}

fn assert_unpacked(folder: &Path, links: &[&str], replaced: &[&str]) {
    for link in links {
        assert_eq!(fs::read(folder.join(link)).unwrap(), OLD, "{link}");
    }
    for member in replaced {
        assert_eq!(fs::read(folder.join(member)).unwrap(), NEW, "{member}");
    }
    assert_eq!(fs::read(folder.join("other")).unwrap(), b"other");
}

/// The same with archives GNU tar made from files with several names, one of
/// them sparse.
#[cfg(target_os = "linux")]
#[test]
fn hard_links_of_gnu_tar_archives_survive_a_replaced_member() {
    use std::os::unix::fs::FileExt;
    if !has_gnu_tar() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let files = root.path().join("files");
    fs::create_dir(&files).unwrap();
    fs::write(files.join("a"), OLD).unwrap();
    let sparse = fs::File::create(files.join("s")).unwrap();
    sparse.set_len(1 << 20).unwrap();
    sparse.write_all_at(OLD, 512 << 10).unwrap();
    drop(sparse);
    for (link, target) in [("b", "a"), ("c", "a"), ("t", "s")] {
        fs::hard_link(files.join(target), files.join(link)).unwrap();
    }
    let holes = fs::read(files.join("s")).unwrap();
    for (format, names) in [
        ("--format=gnu", &["a", "b", "c", "s", "t"][..]),
        ("--format=posix", &["a", "b", "c"]),
        ("--format=ustar", &["a", "b", "c"]),
    ] {
        let archive = root.path().join("gnu.tar");
        let mut arguments = vec!["-cf", "../gnu.tar", "-b", "2", format];
        if names.contains(&"s") {
            arguments.push("-S");
        }
        arguments.extend(names);
        run_tar(&arguments, &files);
        let before = fs::read(&archive).unwrap();
        let replaced: &[&str] = if names.contains(&"s") {
            assert!(before.len() < 64 << 10, "not stored as a sparse file");
            &["a", "s"]
        } else {
            &["a"]
        };
        add(
            &archive,
            &replaced.iter().map(|name| (*name, NEW)).collect::<Vec<_>>(),
        );
        let after = fs::read(&archive).unwrap();
        // GNU tar pads the end of the archive with zeros of its own.
        let end = before.iter().rposition(|byte| *byte != 0).unwrap() / 512 * 512 + 512;
        let trimmed = [&before[..end], &[0; 1024]].concat();
        assert_only_appended(&trimmed, &after, replaced);
        for link in ["b", "c"] {
            assert_eq!(browsed(&archive, link).as_deref(), Some(OLD), "{link}");
        }
        assert_eq!(browsed(&archive, "a").as_deref(), Some(NEW));
        let out = root.path().join(format);
        fs::create_dir(&out).unwrap();
        run_tar(&["-xf", archive.to_str().unwrap()], &out);
        for name in names {
            let expected = match *name {
                "a" | "s" => NEW,
                "t" => &holes,
                _ => OLD,
            };
            assert!(fs::read(out.join(name)).unwrap() == expected, "{name}");
        }
    }
}

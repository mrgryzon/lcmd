//! Sparse files in many pieces in TAR archives, whose map goes on in blocks
//! behind the header: they are not supported, but what is stored after them is
//! neither left out without a word nor lost.
use std::fs;
use std::path::{Path, PathBuf};

use tar::EntryType::{GNUSparse, Regular};

use crate::jobs::{JobCtx, Outcome};
use crate::location::ArchivePath;
use crate::ops::Copy;
use crate::vfs::ArchiveVfs;
use crate::vfs::archive::Codec;
use crate::{CancelToken, EntryKind, Location, Vfs};

use super::private::{self, Bounds};
use super::tar_replace_tests::{browsed, compress};
use super::tests::{await_job, manager, tar_entry_bytes, tar_with};
use super::{AddToArchive, TestArchive, Unpack};

/// `d/a`, the sparse file `d/s` and `d/z`. The data of the sparse file ends
/// with zeros, which look like the end of the archive, or with something else.
fn made(maps: usize, zeros: bool) -> Vec<u8> {
    let mut data = vec![b's'; 8192];
    if zeros {
        data[2048..].fill(0);
    }
    tar_with(|builder| {
        tar_entry_bytes(builder, "d/a", Regular, 0o644, None, b"a");
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(GNUSparse);
        header.set_path("d/s").unwrap();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.as_gnu_mut().unwrap().set_real_size(1 << 20);
        header.as_gnu_mut().unwrap().set_is_extended(true);
        header.set_cksum();
        let mut map = vec![b'1'; maps * 512];
        map[maps * 512 - 8] = 0;
        builder.append(&header, &[map, data].concat()[..]).unwrap();
        tar_entry_bytes(builder, "d/z", Regular, 0o644, None, b"behind");
    })
}

/// The same from GNU tar, with a file of this many pieces.
#[cfg(target_os = "linux")]
fn gnu(pieces: u64, zeros: bool) -> Vec<u8> {
    use std::os::unix::fs::FileExt as _;
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("d");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("a"), b"a").unwrap();
    fs::write(folder.join("z"), b"behind").unwrap();
    let sparse = fs::File::create(folder.join("s")).unwrap();
    for piece in 0..pieces {
        sparse.write_all_at(&[b's'; 4096], piece << 16).unwrap();
    }
    let end = [if zeros { 0 } else { b's' }; 16384];
    sparse.write_all_at(&end, pieces << 16).unwrap();
    super::tar_replace_tests::run_tar(
        &[
            "-cf",
            "x.tar",
            "-S",
            "--hole-detection=seek",
            "--format=gnu",
            "d/a",
            "d/s",
            "d/z",
        ],
        root.path(),
    );
    let bytes = fs::read(root.path().join("x.tar")).unwrap();
    assert_eq!((bytes[1024 + 156], bytes[1024 + 482]), (b'S', 1));
    bytes
}

fn archives() -> Vec<(String, Vec<u8>)> {
    let mut archives = Vec::new();
    for zeros in [true, false] {
        for maps in [1, 3] {
            archives.push((format!("made {maps} {zeros}"), made(maps, zeros)));
        }
        #[cfg(target_os = "linux")]
        if super::tar_replace_tests::has_gnu_tar() {
            for pieces in [10, 60] {
                archives.push((format!("GNU tar {pieces} {zeros}"), gnu(pieces, zeros)));
            }
        }
    }
    archives
}

fn inside(archive: &Path, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(archive)),
        inner: ArchivePath(inner.into()),
    }
}

/// The names in `folder`, after a look at the content.
fn unpacked(folder: &Path) -> Vec<String> {
    assert_eq!(fs::read(folder.join("z")).unwrap(), b"behind");
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn members_after_a_sparse_file_in_many_pieces_are_found_everywhere() {
    for (what, bytes) in archives() {
        for (codec, file) in [(Codec::None, "x.tar"), (Codec::Gzip, "x.tar.gz")] {
            let what = format!("{what} {file}");
            let root = tempfile::tempdir().unwrap();
            let archive = root.path().join(file);
            fs::write(&archive, compress(codec, &bytes)).unwrap();

            let mut shown = Vec::new();
            ArchiveVfs::default()
                .read_dir(
                    &inside(&archive, "d"),
                    &CancelToken::default(),
                    &mut |part| {
                        shown.extend(
                            part.into_iter()
                                .map(|entry| (entry.name.clone(), entry.kind)),
                        );
                    },
                )
                .unwrap();
            let expected = [
                ("a".into(), EntryKind::File),
                ("s".into(), EntryKind::Special),
                ("z".into(), EntryKind::File),
            ];
            assert_eq!(shown, expected, "{what}");
            assert_eq!(browsed(&archive, "d/a").unwrap(), b"a", "{what}");
            assert_eq!(browsed(&archive, "d/z").unwrap(), b"behind", "{what}");

            let out = root.path().join("out");
            let outcome = await_job(&manager(), Unpack::new(&archive, &out));
            let Outcome::Partial { skipped, .. } = outcome else {
                panic!("{what}: {outcome:?}");
            };
            assert_eq!(skipped, [Location::local(out.join("d/s"))], "{what}");
            assert_eq!(unpacked(&out.join("d")), ["a", "z"], "{what}");

            let copied = root.path().join("copied");
            fs::create_dir(&copied).unwrap();
            let outcome = await_job(
                &manager(),
                Copy::new(vec![inside(&archive, "d")], Location::local(&copied)),
            );
            assert!(
                matches!(outcome, Outcome::Partial { .. }),
                "{what}: {outcome:?}"
            );
            assert_eq!(unpacked(&copied.join("d")), ["a", "z"], "{what}");

            // Not "OK": the sparse file is not there after Unpack.
            let outcome = await_job(&manager(), TestArchive::new(&archive));
            let Outcome::Partial { skipped, .. } = outcome else {
                panic!("{what}: {outcome:?}");
            };
            assert_eq!(skipped, [inside(&archive, "d/s")], "{what}");

            let bounds = Bounds {
                max_entries: 10,
                max_bytes: 1 << 20,
                max_depth: 2,
            };
            let ctx = JobCtx::detached(CancelToken::default());
            let (_, members) = private::members(&archive, &archive, bounds, &ctx).unwrap();
            let names: Vec<_> = members.iter().map(|member| member.path.clone()).collect();
            assert_eq!(names, ["d/a", "d/s", "d/z"].map(PathBuf::from), "{what}");
        }
    }
}

#[test]
fn a_replaced_sparse_file_is_no_fault_in_a_test() {
    let mut bytes = made(1, true);
    bytes.truncate(bytes.len() - 1024);
    bytes.extend(tar_with(|builder| {
        tar_entry_bytes(builder, "d/s", Regular, 0o644, None, b"new");
    }));
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("x.tar");
    fs::write(&archive, bytes).unwrap();
    assert_eq!(browsed(&archive, "d/s").unwrap(), b"new");
    let outcome = await_job(&manager(), TestArchive::new(&archive));
    assert_eq!(outcome, Outcome::Ok);
}

#[test]
fn adding_behind_a_sparse_file_in_many_pieces_is_refused() {
    for (what, bytes) in archives() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("x.tar");
        fs::write(&archive, &bytes).unwrap();
        let new = tempfile::NamedTempFile::new().unwrap();
        let outcome = await_job(
            &manager(),
            AddToArchive::new(&archive, vec![Location::local(new.path())], PathBuf::new()),
        );
        let Outcome::Failed(error) = outcome else {
            panic!("{what}: {outcome:?}");
        };
        assert!(error.to_string().contains("sparse"), "{what}: {error}");
        assert!(fs::read(&archive).unwrap() == bytes, "{what}: changed");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1, "{what}");
    }
}

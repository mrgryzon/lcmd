//! TAR archives made of several compressed streams (`bgzip`, `pigz -i`,
//! `cat a.gz b.gz`), padding and other data after them, damaged ones, and
//! members whose names a rewrite keeps as they are.
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::jobs::FailureText;
use crate::jobs::{ConflictPolicy, JobCtx, JobKind, Operation, Outcome, Plan};
use crate::vfs::archive::Codec;
use crate::{Location, Vfs, VfsError};

use super::limits::Limits;
use super::rewrite::rewrite_tar_body;
use super::tar_replace_tests::{
    add, assert_only_appended, browsed, compress, has_gnu_tar, run_tar, stream,
};
use super::tests::{await_job, manager, tar_entry_bytes, tar_with};
use super::{AddToArchive, DeleteFromZip, TestArchive, Unpack};

const CODECS: [(Codec, &str); 4] = [
    (Codec::Gzip, "x.tar.gz"),
    (Codec::Bzip2, "x.tar.bz2"),
    (Codec::Xz, "x.tar.xz"),
    (Codec::Zstd, "x.tar.zst"),
];

/// Bytes that do not compress.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

fn members() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("first", noise(3000)),
        ("second", noise(5000)),
        ("third", b"three".to_vec()),
    ]
}

fn sample_tar() -> Vec<u8> {
    tar_with(|builder| {
        for (name, data) in members() {
            tar_entry_bytes(builder, name, tar::EntryType::Regular, 0o644, None, &data);
        }
    })
}

fn add_outcome(archive: &Path) -> Outcome {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("new");
    fs::write(&file, b"new").unwrap();
    await_job(
        &manager(),
        AddToArchive::new(archive, vec![Location::local(file)], PathBuf::new()),
    )
}

fn unpack_outcome(archive: &Path, target: &Path) -> Outcome {
    await_job(
        &manager(),
        Unpack::new(archive, target).with_conflict_policy(ConflictPolicy::Skip),
    )
}

/// The archive reads completely everywhere, and so it does with a file added.
fn assert_complete(codec: Codec, archive: &Path, before: &[u8], what: &str) {
    let check = |added: bool| {
        let what = format!("{what} {codec:?} added: {added}");
        assert_eq!(
            await_job(&manager(), TestArchive::new(archive)),
            Outcome::Ok,
            "{what}"
        );
        let out = tempfile::tempdir().unwrap();
        assert_eq!(unpack_outcome(archive, out.path()), Outcome::Ok, "{what}");
        for (name, data) in members() {
            assert!(browsed(archive, name).unwrap() == data, "{what} {name}");
            let unpacked = fs::read(out.path().join(name)).unwrap_or_default();
            assert!(unpacked == data, "{what} {name}");
        }
    };
    check(false);
    add(archive, &[("new", b"new")]);
    assert_only_appended(before, &stream(codec, archive), &["new"]);
    check(true);
}

#[test]
fn members_of_every_compressed_stream_are_unpacked_tested_and_kept() {
    let tar = sample_tar();
    let root = tempfile::tempdir().unwrap();
    for (codec, name) in CODECS {
        // Cut within a header, within data and at a member; one stream is empty.
        let mut bytes = Vec::new();
        for part in [&tar[..100], &tar[100..5000], &[], &tar[5000..]] {
            bytes.extend(compress(codec, part));
        }
        let archive = root.path().join(name);
        fs::write(&archive, bytes).unwrap();
        assert_complete(codec, &archive, &tar, "streams");
    }
}

#[test]
fn data_after_the_last_stream_is_ignored_as_the_browser_ignores_it() {
    let tar = sample_tar();
    let root = tempfile::tempdir().unwrap();
    for (codec, name) in CODECS {
        for (what, tail) in [
            ("padding", &[0; 512][..]),
            ("padding of 5", &[0; 5]),
            ("garbage", b"garbage after the end"),
            ("one byte", b"\x1f"),
            ("padded garbage", b"\0\0\0\0garbage"),
        ] {
            let mut bytes = compress(codec, &tar[..5000]);
            bytes.extend(compress(codec, &tar[5000..]));
            bytes.extend(tail);
            let archive = root.path().join(name);
            fs::write(&archive, bytes).unwrap();
            assert_complete(codec, &archive, &tar, what);
        }
    }
}

#[test]
fn xz_padding_between_streams_is_skipped() {
    let tar = sample_tar();
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("x.tar.xz");
    let mut bytes = compress(Codec::Xz, &tar[..5000]);
    bytes.extend([0; 8]);
    bytes.extend(compress(Codec::Xz, &tar[5000..]));
    fs::write(&archive, bytes).unwrap();
    assert_complete(Codec::Xz, &archive, &tar, "padding between");
}

/// The archive is refused by every job, and F5 leaves its bytes alone.
fn assert_refused(archive: &Path, bytes: &[u8], what: &str) {
    fs::write(archive, bytes).unwrap();
    let out = tempfile::tempdir().unwrap();
    for outcome in [
        add_outcome(archive),
        unpack_outcome(archive, out.path()),
        await_job(&manager(), TestArchive::new(archive)),
    ] {
        assert!(matches!(outcome, Outcome::Failed(_)), "{what}: {outcome:?}");
    }
    assert!(fs::read(archive).unwrap() == bytes, "{what}: changed");
}

#[test]
fn a_stream_that_ends_early_never_becomes_a_shorter_archive() {
    let tar = tar_with(|builder| {
        let kind = tar::EntryType::Regular;
        tar_entry_bytes(builder, "a", kind, 0o644, None, &noise(700));
        tar_entry_bytes(builder, "b", kind, 0o644, None, b"b");
    });
    let root = tempfile::tempdir().unwrap();
    for (codec, name) in CODECS {
        let archive = root.path().join(name);
        // The second stream starts within the data of `a`.
        let first = compress(codec, &tar[..900]);
        let whole = [first.clone(), compress(codec, &tar[900..])].concat();
        let step = 1 + (whole.len() - first.len()) / 40;
        for cut in (first.len()..whole.len())
            .step_by(step)
            .chain([whole.len() - 1])
        {
            assert_refused(&archive, &whole[..cut], &format!("{codec:?} cut at {cut}"));
        }
        // A second stream that is not recognised, between two members.
        let first = compress(codec, &tar[..512 * 3]);
        let mut damaged = [first.clone(), compress(codec, &tar[512 * 3..])].concat();
        damaged[first.len()] ^= 0xFF;
        assert_refused(&archive, &damaged, &format!("{codec:?} damaged start"));
    }
    // The checksum of the last stream does not match.
    let archive = root.path().join("sum.tar.gz");
    let mut bytes = compress(Codec::Gzip, &tar);
    let at = bytes.len() - 8;
    bytes[at] ^= 0xFF;
    assert_refused(&archive, &bytes, "checksum");
}

#[test]
fn the_ratio_limit_counts_every_stream() {
    let limits = Limits { max_ratio: 50 };
    let root = tempfile::tempdir().unwrap();
    for (codec, name) in CODECS {
        let small = tar_with(|builder| {
            tar_entry_bytes(
                builder,
                "small",
                tar::EntryType::Regular,
                0o644,
                None,
                &noise(2000),
            );
        });
        let members = &small[..small.len() - 1024];
        let bomb = tar_with(|builder| {
            tar_entry_bytes(
                builder,
                "bomb",
                tar::EntryType::Regular,
                0o644,
                None,
                &vec![0; 4 << 20],
            );
        });
        let zeros = vec![0_u8; 4 << 20];
        for (what, first, second) in [
            ("declared", members, &bomb),
            ("after the end", &small[..], &zeros),
        ] {
            let archive = root.path().join(name);
            let bytes = [compress(codec, first), compress(codec, second)].concat();
            fs::write(&archive, bytes).unwrap();
            let out = tempfile::tempdir().unwrap();
            let outcome = await_job(
                &manager(),
                Unpack::new(&archive, out.path()).with_limits(limits),
            );
            let Outcome::Failed(error) = outcome else {
                panic!("{codec:?} {what}: {outcome:?}");
            };
            assert!(
                error.contains("compression ratio limit exceeded"),
                "{error}"
            );
            assert!(!out.path().join("bomb").exists());
        }
    }
}

/// `cat a.tar.gz b.tar.gz`: the first archive ends with its end marker, and
/// neither the browser nor `tar` looks behind it.
#[test]
fn a_second_archive_after_the_end_marker_stays_unread() {
    let first = sample_tar();
    let second = tar_with(|builder| {
        tar_entry_bytes(
            builder,
            "hidden",
            tar::EntryType::Regular,
            0o644,
            None,
            b"x",
        );
    });
    let root = tempfile::tempdir().unwrap();
    for (codec, name) in CODECS {
        let archive = root.path().join(name);
        let bytes = [compress(codec, &first), compress(codec, &second)].concat();
        fs::write(&archive, bytes).unwrap();
        let location = Location::Archive {
            container: Box::new(Location::local(&archive)),
            inner: crate::location::ArchivePath("hidden".into()),
        };
        assert!(
            crate::vfs::ArchiveVfs::default().stat(&location).is_err(),
            "shown"
        );
        assert_complete(codec, &archive, &first, "two archives");
    }
}

fn raw_entry(builder: &mut tar::Builder<Vec<u8>>, name: &[u8], dir: bool, data: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(if dir {
        tar::EntryType::Directory
    } else {
        tar::EntryType::Regular
    });
    header.set_mode(if dir { 0o755 } else { 0o644 });
    header.set_mtime(1_700_000_000);
    header.set_size(data.len() as u64);
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_cksum();
    builder.append(&header, data).unwrap();
}

/// Names Unpack or the browser map, move or leave out.
fn odd_names() -> Vec<u8> {
    tar_with(|builder| {
        raw_entry(builder, b"./", true, b"");
        raw_entry(builder, b"./a", false, b"old");
        raw_entry(builder, b".//dir/./b", false, b"b");
        raw_entry(builder, b"../up", false, b"up");
        raw_entry(builder, b"/abs", false, b"abs");
        raw_entry(builder, b"C:/drive", false, b"drive");
        raw_entry(builder, b"latin\xE9", false, b"latin");
        raw_entry(builder, b"/", false, b"nameless");
        raw_entry(builder, b"", false, b"empty");
    })
}

#[test]
fn a_rewrite_keeps_members_whatever_their_names() {
    let before = odd_names();
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("odd.tar");
    fs::write(&archive, &before).unwrap();
    add(&archive, &[("a", b"new")]);
    assert_only_appended(&before, &fs::read(&archive).unwrap(), &["a"]);
    assert_eq!(browsed(&archive, "a").unwrap(), b"new");
    assert_eq!(browsed(&archive, "dir/b").unwrap(), b"b");
    assert_eq!(browsed(&archive, "abs").unwrap(), b"abs");
}

/// Rewrites the TAR stream `input` without the members `excluded`.
struct Exclude {
    input: Vec<u8>,
    excluded: Vec<PathBuf>,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Operation for Exclude {
    fn kind(&self) -> JobKind {
        JobKind::Pack
    }

    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let rewritten = rewrite_tar_body(
            &self.input[..],
            Vec::new(),
            Path::new("odd.tar"),
            &self.excluded,
            &[],
            Path::new(""),
            ctx,
            &mut Vec::new(),
        );
        match rewritten {
            Ok(bytes) => {
                *self.output.lock().unwrap() = bytes;
                Outcome::Ok
            }
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}

#[test]
fn members_left_out_of_a_rewrite_are_matched_by_their_shown_names() {
    let before = odd_names();
    let outside = crate::vfs::archive::member_names::outside_folder_name();
    let output = Arc::new(Mutex::new(Vec::new()));
    let job = Exclude {
        input: before,
        excluded: vec!["a".into(), "dir".into(), "abs".into(), outside.into()],
        output: output.clone(),
    };
    assert_eq!(await_job(&manager(), job), Outcome::Ok);
    let after = output.lock().unwrap().clone();
    let names: Vec<_> = tar::Archive::new(&after[..])
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path_bytes().into_owned())
        .collect();
    assert_eq!(
        names,
        [&b"./"[..], b"C:/drive", b"latin\xE9", b"/", b""].map(<[u8]>::to_vec)
    );
}

#[test]
fn files_are_added_to_an_archive_of_the_current_folder() {
    if !has_gnu_tar() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let files = root.path().join("files");
    fs::create_dir_all(files.join("sub")).unwrap();
    fs::write(files.join("a"), b"old").unwrap();
    fs::write(files.join("sub/b"), b"b").unwrap();
    run_tar(&["-czf", "../dot.tar.gz", "."], &files);
    let archive = root.path().join("dot.tar.gz");
    add(&archive, &[("a", b"new")]);
    let out = root.path().join("out");
    assert_eq!(
        await_job(&manager(), Unpack::new(&archive, &out)),
        Outcome::Ok
    );
    assert_eq!(fs::read(out.join("a")).unwrap(), b"new");
    assert_eq!(fs::read(out.join("sub/b")).unwrap(), b"b");
    assert!(run_tar(&["-tf", "dot.tar.gz"], root.path()).starts_with("./\n"));
}

/// The same for ZIP, which adds and deletes.
#[test]
fn a_zip_rewrite_keeps_members_whatever_their_names() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("odd.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    writer.add_directory("./", options).unwrap();
    for name in ["./a", "../up", "/abs", "C:/drive", "gone"] {
        writer.start_file(name, options).unwrap();
        writer.write_all(name.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
    add(&archive, &[("a", b"new")]);
    assert_eq!(
        await_job(
            &manager(),
            DeleteFromZip::new(&archive, vec!["gone".into()])
        ),
        Outcome::Ok
    );
    let zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    let names: Vec<_> = zip
        .file_names()
        .map(|name| name.unwrap().into_owned())
        .collect();
    assert_eq!(names, ["./", "../up", "/abs", "C:/drive", "a"]);
    assert_eq!(browsed(&archive, "a").unwrap(), b"new");
}

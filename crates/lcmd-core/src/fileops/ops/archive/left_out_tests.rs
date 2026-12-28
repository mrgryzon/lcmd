//! Links that lead outside the destination: every format leaves them out,
//! unpacks the rest and says so. (7z and RAR: `external_links_tests`; file
//! systems: `lcmd-core/tests/squashfs.rs`.)
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use tar::EntryType::{Directory, Link, Regular, Symlink};

use super::tests::{await_job, files_below, manager, tar_entry_bytes, tar_with};
use super::{TestArchive, Unpack};
use crate::jobs::{LeftOutLinks, MAX_LISTED_LINKS, Outcome};
use crate::ops::Copy;
use crate::vfs::archive::iso::test_builder::IsoBuilder;
use crate::{Location, location::ArchivePath};

/// The links of an outcome that has nothing else to report, by their paths in
/// the archive, with the reasons.
pub(super) fn links_of(outcome: &Outcome, archive: &Path) -> Vec<(String, String)> {
    let Outcome::Partial {
        errors,
        skipped,
        links,
    } = outcome
    else {
        panic!("{}: {outcome:?}", archive.display());
    };
    assert!(errors.is_empty() && skipped.is_empty(), "{outcome:?}");
    assert_eq!(links.count(), links.listed().len() as u64);
    let mut listed: Vec<_> = links
        .listed()
        .iter()
        .map(|link| match &link.location {
            Location::Archive { container, inner } => {
                assert_eq!(**container, Location::local(archive));
                let name = super::names::slashed(&inner.0.to_string_lossy()).into_owned();
                (name, link.message.to_string())
            }
            other => panic!("{other}"),
        })
        .collect();
    listed.sort();
    listed
}

/// Checks that exactly the links `expected` (with a part of the reason) are
/// reported.
pub(super) fn assert_left_out(outcome: &Outcome, archive: &Path, expected: &[(&str, &str)]) {
    let found = links_of(outcome, archive);
    let names: Vec<_> = found.iter().map(|(name, _)| name.as_str()).collect();
    let mut wanted = expected.to_vec();
    wanted.sort_unstable();
    let wanted_names: Vec<_> = wanted.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, wanted_names, "{}: {found:?}", archive.display());
    for ((name, message), (_, reason)) in found.iter().zip(wanted) {
        assert!(message.contains(reason), "{name}: {message}");
    }
}

/// The links below `folder`.
pub(super) fn links_below(folder: &Path) -> Vec<PathBuf> {
    walkdir::WalkDir::new(folder)
        .into_iter()
        .map(Result::unwrap)
        .filter(walkdir::DirEntry::path_is_symlink)
        .map(|entry| entry.path().strip_prefix(folder).unwrap().to_path_buf())
        .collect()
}

/// A folder with a `secret`, and an empty folder `outside`, next to where the
/// archives are unpacked.
pub(super) struct Place(tempfile::TempDir);

impl Place {
    pub(super) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("outside")).unwrap();
        fs::write(root.path().join("secret"), "secret").unwrap();
        Self(root)
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    pub(super) fn assert_untouched(&self) {
        assert_eq!(files_below(&self.path("outside")), [] as [PathBuf; 0]);
        assert_eq!(fs::read(self.path("secret")).unwrap(), b"secret");
    }

    pub(super) fn unpack(&self, archive: &Path) -> Outcome {
        await_job(&manager(), Unpack::new(archive, self.path("out")))
    }

    /// The data of every file in the destination, sorted.
    pub(super) fn data(&self) -> Vec<String> {
        // (A link to the folder it is in would be followed without end.)
        let mut data: Vec<_> = walkdir::WalkDir::new(self.path("out"))
            .into_iter()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| fs::read_to_string(entry.path()).unwrap())
            .collect();
        data.sort();
        data
    }
}

/// Whether links cannot be made here (Windows without the privilege).
fn no_links() -> bool {
    #[cfg(windows)]
    {
        let root = tempfile::tempdir().unwrap();
        if std::os::windows::fs::symlink_file("x", root.path().join("link")).is_err() {
            eprintln!("skipped: this user may not create symbolic links");
            return true;
        }
    }
    false
}

const LINKS: &[(&str, &str)] = &[
    ("absolute", "/etc/passwd"),
    ("climb", "../secret"),
    ("a/deep", "../../secret"),
    ("a/up", ".."),
    ("chain", "a/up/../secret"),
    ("below", "../outside"),
    ("same", "../outside"),
];

const UNSAFE: &[(&str, &str)] = &[
    ("absolute", "outside the destination folder: /etc/passwd"),
    ("climb", "outside the destination folder: ../secret"),
    ("a/deep", "../../secret"),
    ("chain", "a/up/../secret"),
    ("below", "../outside"),
    ("same", "../outside"),
];

/// The data of the files that go with [`LINKS`].
const DATA: [&str; 4] = ["below", "first", "inner", "last"];

#[test]
fn tar_archives_unpack_without_their_unsafe_links() {
    if no_links() {
        return;
    }
    let tar = tar_with(|builder| {
        tar_entry_bytes(builder, "first", Regular, 0o644, None, b"first");
        for (name, target) in LINKS {
            tar_entry_bytes(builder, name, Symlink, 0o777, Some(target), b"");
        }
        for (name, target) in [
            ("hard-absolute", "/etc/passwd"),
            ("hard-climb", "../secret"),
            ("hard-link", "climb"),
            ("hard-hard", "hard-link"),
        ] {
            tar_entry_bytes(builder, name, Link, 0o644, Some(target), b"");
        }
        tar_entry_bytes(builder, "below/file", Regular, 0o644, None, b"below");
        tar_entry_bytes(builder, "same", Directory, 0o755, None, b"");
        tar_entry_bytes(builder, "same/inner", Regular, 0o644, None, b"inner");
        tar_entry_bytes(builder, "last", Regular, 0o644, None, b"last");
    });
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&tar).unwrap();
    let mut expected = UNSAFE.to_vec();
    expected.extend([
        ("hard-absolute", "outside the destination folder"),
        ("hard-climb", "outside the destination folder"),
        ("hard-link", "was not unpacked: climb"),
        ("hard-hard", "was not unpacked: hard-link"),
    ]);
    for (name, bytes) in [("a.tar", tar), ("a.tar.gz", gz.finish().unwrap())] {
        let place = Place::new();
        let archive = place.path(name);
        fs::write(&archive, bytes).unwrap();
        assert_left_out(&place.unpack(&archive), &archive, &expected);
        assert_eq!(place.data(), DATA);
        assert_eq!(links_below(&place.path("out")), [Path::new("a/up")]);
        place.assert_untouched();
        assert_eq!(
            await_job(&manager(), TestArchive::new(&archive)),
            Outcome::Ok
        );
    }
}

#[test]
fn zip_archives_unpack_without_their_unsafe_links() {
    if no_links() {
        return;
    }
    let place = Place::new();
    let archive = place.path("a.zip");
    let options = zip::write::SimpleFileOptions::default();
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    let mut file = |name: &str, data: &str| {
        zip.start_file(name, options).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    };
    file("first", "first");
    file("below/file", "below");
    file("same/inner", "inner");
    for (name, target) in LINKS {
        zip.add_symlink(*name, *target, options).unwrap();
    }
    zip.add_symlink("endless", "x/".repeat(5000), options)
        .unwrap();
    zip.start_file("last", options).unwrap();
    zip.write_all(b"last").unwrap();
    zip.finish().unwrap();
    let mut expected = UNSAFE.to_vec();
    expected.push(("endless", "no usable path"));
    // The names of the links are taken by folders: the browser shows them so.
    for link in &mut expected {
        match link.0 {
            "below" => link.0 = "below (2)",
            "same" => link.0 = "same (2)",
            _ => {}
        }
    }
    assert_left_out(&place.unpack(&archive), &archive, &expected);
    assert_eq!(place.data(), DATA);
    assert_eq!(links_below(&place.path("out")), [Path::new("a/up")]);
    place.assert_untouched();
    assert_eq!(
        await_job(&manager(), TestArchive::new(&archive)),
        Outcome::Ok
    );
}

#[test]
fn disc_images_unpack_without_their_unsafe_links() {
    if no_links() {
        return;
    }
    let place = Place::new();
    let archive = place.path("a.iso");
    let mut image = IsoBuilder::new("links")
        .file("first", b"first")
        .file("last", b"last");
    for (name, target) in LINKS.iter().filter(|(name, _)| !name.starts_with("a/")) {
        image = image.symlink(name, target);
    }
    fs::write(&archive, image.build().bytes).unwrap();
    let expected: Vec<_> = UNSAFE
        .iter()
        .copied()
        .filter(|(name, _)| !name.starts_with("a/"))
        .collect();
    assert_left_out(&place.unpack(&archive), &archive, &expected);
    assert_eq!(place.data(), ["first", "last"]);
    assert_eq!(links_below(&place.path("out")), [] as [PathBuf; 0]);
    place.assert_untouched();
    assert_eq!(
        await_job(&manager(), TestArchive::new(&archive)),
        Outcome::Ok
    );
}

/// A later copy of a member counts, so only what became of it is reported.
#[test]
fn a_replaced_link_of_a_tar_archive_is_not_reported() {
    let place = Place::new();
    let archive = place.path("a.tar");
    let tar = tar_with(|builder| {
        tar_entry_bytes(builder, "x", Symlink, 0o777, Some("/etc/passwd"), b"");
        tar_entry_bytes(builder, "x", Regular, 0o644, None, b"file");
        tar_entry_bytes(builder, "y", Regular, 0o644, None, b"old");
        tar_entry_bytes(builder, "y", Symlink, 0o777, Some("../secret"), b"");
        tar_entry_bytes(builder, "z", Symlink, 0o777, Some("../secret"), b"");
        tar_entry_bytes(builder, "z", Symlink, 0o777, Some("/etc"), b"");
    });
    fs::write(&archive, tar).unwrap();
    assert_left_out(
        &place.unpack(&archive),
        &archive,
        &[("y", "../secret"), ("z", "/etc")],
    );
    assert_eq!(fs::read(place.path("out/x")).unwrap(), b"file");
    assert!(fs::symlink_metadata(place.path("out/z")).is_err());
}

/// A link that was in the destination before is never followed, also where
/// the archive has a link that is left out.
#[cfg(unix)]
#[test]
fn a_link_in_the_destination_is_not_followed_in_place_of_one_left_out() {
    use crate::jobs::ConflictPolicy;
    let place = Place::new();
    fs::create_dir(place.path("out")).unwrap();
    std::os::unix::fs::symlink(place.path("outside"), place.path("out/below")).unwrap();
    let archive = place.path("a.tar");
    let tar = tar_with(|builder| {
        tar_entry_bytes(builder, "below", Symlink, 0o777, Some("/etc"), b"");
        tar_entry_bytes(builder, "below", Directory, 0o700, None, b"");
        tar_entry_bytes(builder, "below/file", Regular, 0o644, None, b"x");
    });
    fs::write(&archive, tar).unwrap();
    for policy in [ConflictPolicy::Overwrite, ConflictPolicy::Skip] {
        let mut unpack = Unpack::new(&archive, place.path("out"));
        unpack.conflict_policy = policy;
        let _ = await_job(&manager(), unpack);
        place.assert_untouched();
        assert_eq!(
            fs::read_link(place.path("out/below")).unwrap(),
            place.path("outside")
        );
    }
}

fn many_links(count: usize) -> Vec<u8> {
    tar_with(|builder| {
        tar_entry_bytes(builder, "d/file", Regular, 0o644, None, b"file");
        for index in 0..count {
            let name = format!("d/{index}");
            tar_entry_bytes(builder, &name, Symlink, 0o777, Some("../../x"), b"");
        }
    })
}

#[test]
fn many_unsafe_links_are_counted_and_the_first_are_listed() {
    let place = Place::new();
    let archive = place.path("a.tar");
    let count = MAX_LISTED_LINKS + 500;
    fs::write(&archive, many_links(count)).unwrap();
    let source = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: ArchivePath("d".into()),
    };
    fs::create_dir(place.path("copied")).unwrap();
    let copy = Copy::new(vec![source], Location::local(place.path("copied")));
    for outcome in [place.unpack(&archive), await_job(&manager(), copy)] {
        let Outcome::Partial {
            errors,
            skipped,
            links,
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!((errors.len(), skipped.len()), (0, 0));
        assert_eq!(links.count(), count as u64);
        assert_eq!(links.listed().len(), MAX_LISTED_LINKS);
    }
    for folder in ["out", "copied"] {
        assert_eq!(files_below(&place.path(folder)), [Path::new("d/file")]);
    }
}

/// An unpack in an elevated session works on a copy: what it reports is named
/// after the archive the user chose.
#[test]
fn links_of_a_staged_archive_are_reported_for_the_original() {
    let place = Place::new();
    let copy = place.path("copy.tar");
    fs::write(&copy, many_links(2)).unwrap();
    let archive = place.path("a.tar");
    let outcome = place
        .unpack(&copy)
        .with_links_of(&Location::local(&copy), &Location::local(&archive));
    assert_left_out(
        &outcome,
        &archive,
        &[("d/0", "../../x"), ("d/1", "../../x")],
    );
    assert_eq!(Outcome::Ok.with_links(LeftOutLinks::default()), Outcome::Ok);
}

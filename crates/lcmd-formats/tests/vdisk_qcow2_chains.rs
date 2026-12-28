//! QCOW2 overlays (backing files) and images with an external data file made
//! by qemu-img and qemu-io (`fixtures/vdisk/chain-*`, see its README), copied
//! together into one folder: every image reads like `qemu-img convert -O raw`
//! read it (`chains.sha256`), through chains of three, raw, VHDX and QCOW2
//! backing files, extended L2 entries and a base smaller than the overlay;
//! writes change only the top image (and its data file) and keep it
//! consistent (`support/qcow2_check.rs`, like `qemu-img check`); missing,
//! oddly named and unreachable files say why.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images (with their backing
//! and data files) in `DIR`, to check them with `qemu-img check`.

#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/qcow2_check.rs"]
mod qcow2_check;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk::{
    self, Category, Disk, DiskError, ParentProblem, Refusal, Siblings, WriteSupport, parent,
};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, FsKind, Location, Vfs, WriteOpts};

/// Every file of the chain fixtures, and the image `qcow2-backing.qcow2`
/// overlays.
const FILES: &[&str] = &[
    "chain-base.img",
    "chain-base.qcow2",
    "chain-base.vhdx",
    "chain-mid.qcow2",
    "chain-top.qcow2",
    "chain-raw.qcow2",
    "chain-sub.qcow2",
    "chain-vhdx.qcow2",
    "chain-grow.qcow2",
    "chain-data.qcow2",
    "chain-data.raw",
    "chain-ext.qcow2",
    "chain-ext.img",
    "qcow2-v3.qcow2",
    "qcow2-backing.qcow2",
];

/// The fixtures in a temporary folder.
fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in FILES {
        fs::write(dir.path().join(name), fixtures::vdisk(name)).unwrap();
    }
    dir
}

/// The disk of the local image `path`, its chain resolved.
fn open(path: &Path) -> Result<Disk, DiskError> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let kind = vdisk::probe_file(path).expect("a disk image");
    let siblings = Siblings::of(path);
    let disk = vdisk::open_disk_with(&mut file, len, kind, siblings.as_ref())?;
    let chain = parent::resolve(
        &disk,
        Some(path),
        vdisk::CONTAINERS,
        &CancelToken::default(),
    )?;
    Ok(parent::assemble(disk, chain))
}

/// The logical bytes of the local image `path`.
fn logical(path: &Path) -> Vec<u8> {
    let disk = open(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut bytes = Vec::new();
    disk.reader(fs::File::open(path).unwrap())
        .read_to_end(&mut bytes)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    bytes
}

fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

fn refused(path: &Path) -> Refusal {
    match open(path) {
        Err(DiskError::Refused(refusal)) => *refusal,
        Err(other) => panic!("{}: not a refusal: {other}", path.display()),
        Ok(_) => panic!("{}: opened", path.display()),
    }
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut all: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })
    .unwrap_or_else(|error| panic!("{location}: {error}"));
    let mut names: Vec<String> = all
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap_or_else(|error| panic!("{location}: {error}"))
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// Replaces the bytes `from` by `to` (as long) in the file `path`, once.
fn patch(path: &Path, from: &[u8], to: &[u8]) {
    let mut bytes = fs::read(path).unwrap();
    let at = bytes
        .windows(from.len())
        .position(|window| window == from)
        .unwrap_or_else(|| panic!("{}: no {from:?}", path.display()));
    bytes[at..at + to.len()].copy_from_slice(to);
    fs::write(path, bytes).unwrap();
}

#[test]
fn overlays_and_data_files_read_like_qemu_img_convert() {
    let dir = folder();
    let digests = fs::read_to_string(fixtures::path("vdisk", "chains.sha256")).unwrap();
    let mut count = 0;
    for line in digests.lines() {
        let (digest, name) = line.split_once("  ").unwrap();
        let bytes = logical(&dir.path().join(name));
        assert_eq!(sha256(&bytes), digest, "{name}");
        count += 1;
    }
    assert_eq!(count, 7);
    // The empty overlay reads like its base; the overlay of 8 MiB over a
    // base of 4 MiB reads zeros past the base (as the specification says)
    // where it has no data.
    let base = logical(&dir.path().join("qcow2-v3.qcow2"));
    assert!(logical(&dir.path().join("qcow2-backing.qcow2")) == base);
    let grow = logical(&dir.path().join("chain-grow.qcow2"));
    assert_eq!(grow.len(), 8 << 20);
    assert!(grow[5 << 20..6 << 20].iter().all(|byte| *byte == 0));
    assert!(
        grow[6 << 20..(6 << 20) + 65536]
            .iter()
            .all(|byte| *byte == 0x77)
    );
}

#[test]
fn chains_are_listed_child_first() {
    let dir = folder();
    let disk = open(&dir.path().join("chain-top.qcow2")).unwrap();
    let chain: Vec<(String, &str)> = disk
        .chain()
        .iter()
        .map(|entry| {
            (
                entry
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                entry.kind,
            )
        })
        .collect();
    assert_eq!(
        chain,
        [
            ("chain-mid.qcow2".to_owned(), "archive/qcow2"),
            ("chain-base.qcow2".to_owned(), "archive/qcow2")
        ]
    );
    for (name, kind) in [
        ("chain-raw.qcow2", "archive/disk"),
        ("chain-vhdx.qcow2", "archive/vhdx"),
    ] {
        let disk = open(&dir.path().join(name)).unwrap();
        assert_eq!(disk.chain()[0].kind, kind, "{name}");
    }
}

/// The differencing image that was refused before backing files were read,
/// and the overlay of a VHDX image, browse like folders.
#[test]
fn overlays_open_like_folders() {
    let dir = folder();
    let vfs = ArchiveVfs::default();
    for (name, readme) in [
        ("qcow2-backing.qcow2", &b"hello from qemu-img\n"[..]),
        ("chain-vhdx.qcow2", b"hello from qemu-img\n"),
        ("chain-ext.qcow2", b"hello from qemu-img\n"),
    ] {
        let container = Location::local(dir.path().join(name));
        let root = at(&container, "");
        assert_eq!(
            names(&vfs, &root),
            ["Partition 1 – FAT12 – 3 MiB"],
            "{name}"
        );
        assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/qcow2"));
        let folder = "Partition 1 – FAT12 – 3 MiB";
        assert_eq!(
            names(&vfs, &at(&container, folder)),
            ["Docs", "README.TXT"],
            "{name}"
        );
        assert_eq!(
            read(&vfs, &at(&container, &format!("{folder}/README.TXT"))),
            readme,
            "{name}"
        );
    }
}

/// Keeps copies of `files` of `dir` in `$LCMD_KEEP_IMAGES/<label>/`.
fn keep(dir: &Path, label: &str, files: &[&str]) {
    if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
        let target = Path::new(&keep).join(label);
        fs::create_dir_all(&target).unwrap();
        for name in files {
            fs::copy(dir.join(name), target.join(name)).unwrap();
        }
    }
}

/// Writes a file into the FAT partition of the image `name` of `dir` and
/// reads it back with a new view.
fn write_file(dir: &Path, name: &str, data: &[u8]) {
    let container = Location::local(dir.join(name));
    let folder = "Partition 1 – FAT12 – 3 MiB";
    let file = at(&container, &format!("{folder}/NEW.BIN"));
    {
        let vfs = ArchiveVfs::default();
        let mut writer = vfs
            .open_write(&file, WriteOpts)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        writer.write_all(data).unwrap();
        writer.flush().unwrap();
    }
    let vfs = ArchiveVfs::default();
    assert!(read(&vfs, &file) == data, "{name}");
    assert_eq!(
        read(&vfs, &at(&container, &format!("{folder}/README.TXT"))),
        b"hello from qemu-img\n",
        "{name}"
    );
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|n| u8::try_from((n * 7 + n / 251) % 251).unwrap())
        .collect()
}

/// Writes change the top image only: the backing files
/// keep their bytes, the image stays consistent, and new clusters hold the
/// backing file's bytes where the write does not cover them.
#[test]
fn writes_change_the_overlay_and_keep_the_backing_files() {
    let data = pattern(200_000);
    for (top, changed, kept) in [
        (
            "chain-top.qcow2",
            &["chain-top.qcow2"][..],
            &["chain-mid.qcow2", "chain-base.qcow2"][..],
        ),
        ("chain-raw.qcow2", &["chain-raw.qcow2"], &["chain-base.img"]),
        (
            "chain-sub.qcow2",
            &["chain-sub.qcow2"],
            &["chain-base.qcow2"],
        ),
        (
            "chain-vhdx.qcow2",
            &["chain-vhdx.qcow2"],
            &["chain-base.vhdx"],
        ),
    ] {
        let dir = folder();
        let before: Vec<Vec<u8>> = FILES
            .iter()
            .map(|name| fs::read(dir.path().join(name)).unwrap())
            .collect();
        let disk_before = logical(&dir.path().join(top));
        write_file(dir.path(), top, &data);
        keep(dir.path(), top, FILES);
        for (name, bytes) in FILES.iter().zip(&before) {
            let now = fs::read(dir.path().join(name)).unwrap();
            if changed.contains(name) {
                assert!(now != *bytes, "{top}: {name} changed");
            } else {
                assert!(now == *bytes, "{top}: {name} kept");
            }
        }
        assert!(kept.iter().all(|name| FILES.contains(name)));
        let image = fs::read(dir.path().join(top)).unwrap();
        assert_eq!(
            qcow2_check::check(&image),
            qcow2_check::Check::default(),
            "{top}"
        );
        // Outside the FAT partition (before 1 MiB, and the qemu-io patterns
        // past the volume's data at 3 MiB on) the disk is as it was.
        let disk_after = logical(&dir.path().join(top));
        assert!(disk_after[..1 << 20] == disk_before[..1 << 20], "{top}");
        assert!(disk_after[3 << 20..] == disk_before[3 << 20..], "{top}");
    }
}

/// Images with an external data file are read-only: writing into one (an
/// overlay with a data file, an image with a raw data file) is refused
/// with the reason, and the image, its data file and its backing file keep
/// their bytes.
#[test]
fn images_with_a_data_file_are_read_only() {
    for name in ["chain-ext.qcow2", "chain-data.qcow2"] {
        let dir = folder();
        let disk = open(&dir.path().join(name)).unwrap();
        let WriteSupport::ReadOnly(reason) = disk.write_support() else {
            panic!("{name}: writable");
        };
        assert_eq!(
            reason,
            "QCOW2 images with an external data file are read-only: the data file could belong to another image"
        );
        let container = Location::local(dir.path().join(name));
        let file = at(&container, "Partition 1 – FAT12 – 3 MiB/NEW.BIN");
        let vfs = ArchiveVfs::default();
        let error = match vfs.open_write(&file, WriteOpts) {
            Err(error) => error.to_string(),
            Ok(mut writer) => writer
                .write_all(&pattern(150_000))
                .and_then(|()| writer.flush())
                .expect_err("refused")
                .to_string(),
        };
        assert!(
            error.contains("external data file are read-only"),
            "{name}: {error}"
        );
        for file in FILES {
            assert!(
                fs::read(dir.path().join(file)).unwrap() == fixtures::vdisk(file),
                "{name}: {file} kept"
            );
        }
    }
}

#[test]
fn missing_and_unusable_files_say_why() {
    // A missing backing file lists the paths tried.
    let dir = folder();
    fs::remove_file(dir.path().join("chain-mid.qcow2")).unwrap();
    let refusal = refused(&dir.path().join("chain-top.qcow2"));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    assert_eq!(
        refusal.message,
        "The parent image chain-mid.qcow2 of this differencing image was not found"
    );
    // A raw backing file without a disk image name is not taken: the image
    // stores no identity of its backing file to check.
    let dir = folder();
    fs::copy(
        dir.path().join("chain-base.img"),
        dir.path().join("chain-base.txt"),
    )
    .unwrap();
    let image = dir.path().join("chain-raw.qcow2");
    patch(&image, b"chain-base.img", b"chain-base.txt");
    let refusal = refused(&image);
    let wanted = format!(
        "{}: {}",
        dir.path().join("chain-base.txt").display(),
        parent::NAME_RULE
    );
    assert!(
        refusal
            .items
            .iter()
            .any(|item| item.value.as_deref() == Some(wanted.as_str())),
        "{:#?}",
        refusal.items
    );
    // Without the backing format extension, the probe decides.
    let dir = folder();
    let image = dir.path().join("chain-raw.qcow2");
    let digest = sha256(&logical(&image));
    patch(
        &image,
        &0xE279_2ACA_u32.to_be_bytes(),
        &0x1234_5678_u32.to_be_bytes(),
    );
    assert_eq!(sha256(&logical(&image)), digest);
    // A missing data file lists the paths tried.
    let dir = folder();
    fs::remove_file(dir.path().join("chain-data.raw")).unwrap();
    let refusal = refused(&dir.path().join("chain-data.qcow2"));
    assert_eq!(
        refusal.message,
        "The external data file chain-data.raw of this QCOW2 image was not found"
    );
    assert!(
        refusal.items.iter().any(|item| item.name == "tried"),
        "{:#?}",
        refusal.items
    );
    // A data file without a disk image name is read.
    let dir = folder();
    let image = dir.path().join("chain-ext.qcow2");
    let digest = sha256(&logical(&image));
    fs::rename(
        dir.path().join("chain-ext.img"),
        dir.path().join("chain-ext.dat"),
    )
    .unwrap();
    patch(&image, b"chain-ext.img", b"chain-ext.dat");
    assert_eq!(sha256(&logical(&image)), digest);
    // Inside an archive (no folder), the data file cannot be opened.
    let bytes = fs::read(dir.path().join("chain-data.qcow2")).unwrap();
    let error = vdisk::open_disk(
        &mut std::io::Cursor::new(&bytes),
        bytes.len() as u64,
        vdisk::probe(&bytes[..1024], &[], bytes.len() as u64).unwrap(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("next to a local image"),
        "{error}"
    );
}

/// Data file names that would leave the image's folder (`..`, absolute) are
/// looked for by their file name in the image's folder only.
#[test]
fn data_files_are_looked_for_inside_the_folder() {
    let dir = folder();
    let inner = dir.path().join("inner");
    fs::create_dir(&inner).unwrap();
    for name in ["chain-data.qcow2", "chain-data.raw"] {
        fs::rename(dir.path().join(name), inner.join(name)).unwrap();
    }
    let image = inner.join("chain-data.qcow2");
    // `../in-data.raw` (as long as the stored name) is not opened: only
    // `in-data.raw` in the image's folder would be.
    fs::copy(inner.join("chain-data.raw"), dir.path().join("in-data.raw")).unwrap();
    patch(&image, b"chain-data.raw", b"../in-data.raw");
    let refusal = refused(&image);
    let tried: Vec<PathBuf> = refusal
        .items
        .iter()
        .filter(|item| item.name == "tried")
        .filter_map(|item| item.value.as_deref())
        .map(|value| PathBuf::from(value.split(": ").next().unwrap()))
        .collect();
    assert_eq!(tried, [inner.join("in-data.raw")]);
}

/// An image that another one names as its backing file is not changed: the
/// overlay would no longer read what it was made over.
#[test]
fn backing_files_of_other_images_stay_read_only() {
    let dir = folder();
    let container = Location::local(dir.path().join("chain-mid.qcow2"));
    let file = at(&container, "Partition 1 – FAT12 – 3 MiB/NEW.BIN");
    let vfs = ArchiveVfs::default();
    let error = match vfs.open_write(&file, WriteOpts) {
        Err(error) => error.to_string(),
        Ok(mut writer) => writer
            .write_all(b"data")
            .and_then(|()| writer.flush())
            .expect_err("refused")
            .to_string(),
    };
    assert!(
        error.contains("This image is the parent of chain-top.qcow2"),
        "{error}"
    );
    let before = fs::read(dir.path().join("chain-mid.qcow2")).unwrap();
    assert!(before == fixtures::vdisk("chain-mid.qcow2"));
}

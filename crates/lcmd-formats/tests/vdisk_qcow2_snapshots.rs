//! Internal snapshots of QCOW2 images made by qemu-img and qemu-io
//! (`fixtures/vdisk/qcow2-internal*`, see its README): every snapshot reads
//! like `qemu-img convert -l snapshot.id=N` read it (`qcow2-internal.sha256`),
//! also through a backing file; the image's `Snapshots` folder holds one
//! read-only folder per snapshot with that state's partition and files; the
//! current state stays at the root and can still be changed, which leaves
//! every snapshot as it was and the image consistent
//! (`support/qcow2_check.rs`, like `qemu-img check`).

#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/qcow2_check.rs"]
mod qcow2_check;

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk::{self, Disk, InternalSnapshot, Siblings, WriteSupport, parent};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, Location, Vfs, WriteOpts};

const FILES: &[&str] = &[
    "qcow2-internal.qcow2",
    "qcow2-internal-base.qcow2",
    "qcow2-internal-overlay.qcow2",
];

const PARTITION: &str = "Partition 1 – FAT12 – 3 MiB";

/// The fixtures in a temporary folder.
fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in FILES {
        fs::write(dir.path().join(name), fixtures::vdisk(name)).unwrap();
    }
    dir
}

/// The disk of the local image `path`, its chain resolved.
fn open(path: &Path) -> Disk {
    let mut file = fs::File::open(path).unwrap();
    let len = file.metadata().unwrap().len();
    let kind = vdisk::probe_file(path).expect("a disk image");
    let siblings = Siblings::of(path);
    let disk = vdisk::open_disk_with(&mut file, len, kind, siblings.as_ref()).unwrap();
    let chain = parent::resolve(
        &disk,
        Some(path),
        vdisk::CONTAINERS,
        &CancelToken::default(),
    )
    .unwrap();
    parent::assemble(disk, chain)
}

/// The snapshots of the image `path` and the bytes of each one's disk.
fn snapshot_bytes(path: &Path) -> Vec<(InternalSnapshot, Vec<u8>)> {
    let disk = open(path);
    let mut image = fs::File::open(path).unwrap();
    let snapshots = disk.snapshots(&mut image).unwrap();
    snapshots
        .into_iter()
        .map(|snapshot| {
            let opened = disk.snapshot(&snapshot, &mut image).unwrap();
            assert_eq!(opened.size, snapshot.size);
            assert!(matches!(opened.write_support(), WriteSupport::ReadOnly(_)));
            let mut bytes = Vec::new();
            opened
                .reader(fs::File::open(path).unwrap())
                .read_to_end(&mut bytes)
                .unwrap();
            (snapshot, bytes)
        })
        .collect()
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

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn entries(vfs: &dyn Vfs, location: &Location) -> Vec<Entry> {
    let mut all: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })
    .unwrap_or_else(|error| panic!("{location}: {error}"));
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

fn names(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    entries(vfs, location)
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap_or_else(|error| panic!("{location}: {error}"))
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// The snapshot folders of the image `container`, in table order (the
/// listing is sorted; the ID is not in the name, so they are told apart by
/// name and the order of the table).
fn snapshot_folders(vfs: &dyn Vfs, container: &Location) -> Vec<String> {
    names(vfs, &at(container, "Snapshots"))
}

#[test]
fn snapshots_read_like_qemu_img_convert() {
    let dir = folder();
    let digests = fs::read_to_string(fixtures::path("vdisk", "qcow2-internal.sha256")).unwrap();
    let mut count = 0;
    for line in digests.lines() {
        let (digest, rest) = line.split_once("  ").unwrap();
        let (name, id) = rest.split_once(' ').unwrap();
        let all = snapshot_bytes(&dir.path().join(name));
        let (_, bytes) = all
            .iter()
            .find(|(snapshot, _)| snapshot.id == id)
            .unwrap_or_else(|| panic!("{name}: no snapshot {id}"));
        assert_eq!(sha256(bytes), digest, "{name} snapshot {id}");
        count += 1;
    }
    assert_eq!(count, 4);
    let all = snapshot_bytes(&dir.path().join("qcow2-internal.qcow2"));
    let names: Vec<&str> = all
        .iter()
        .map(|(snapshot, _)| snapshot.name.as_str())
        .collect();
    assert_eq!(names, ["first", "second: a/b", "first"]);
    assert!(all.iter().all(|(snapshot, _)| snapshot.date.is_some()));
    assert!(all.iter().all(|(snapshot, _)| snapshot.size == 4 << 20));
}

#[test]
fn snapshots_are_folders_with_their_own_files() {
    let dir = folder();
    let vfs = ArchiveVfs::default();
    let container = Location::local(dir.path().join("qcow2-internal.qcow2"));
    assert_eq!(names(&vfs, &at(&container, "")), [PARTITION, "Snapshots"]);
    // The current state at the root.
    let root = |path: &str| read(&vfs, &at(&container, &format!("{PARTITION}/{path}")));
    assert_eq!(root("README.TXT"), b"the current state\n");
    assert_eq!(root("CURRENT.TXT"), b"only in the current state\n");
    assert_eq!(
        names(&vfs, &at(&container, &format!("{PARTITION}/Docs"))),
        ["Numbers.txt"]
    );
    let folders = snapshot_folders(&vfs, &container);
    assert_eq!(folders.len(), 3, "{folders:?}");
    // `first (date)`, `first (date) (2)`, `second_ a_b (date)`.
    assert!(folders[0].starts_with("first (") && folders[0].ends_with(')'));
    assert_eq!(folders[1], format!("{} (2)", folders[0]));
    assert!(folders[2].starts_with("second_ a_b ("), "{}", folders[2]);
    for folder in &folders {
        let entry = entries(&vfs, &at(&container, "Snapshots"))
            .into_iter()
            .find(|entry| entry.name.to_string_lossy() == *folder)
            .unwrap();
        assert!(entry.modified.is_some(), "{folder}: dated");
    }
    let file = |folder: &str, path: &str| {
        at(
            &container,
            &format!("Snapshots/{folder}/{PARTITION}/{path}"),
        )
    };
    // The first snapshot: the state as made.
    assert_eq!(
        names(&vfs, &at(&container, &format!("Snapshots/{}", folders[0]))),
        [PARTITION]
    );
    assert_eq!(
        read(&vfs, &file(&folders[0], "README.TXT")),
        b"hello from qemu-img\n"
    );
    assert_eq!(names(&vfs, &file(&folders[0], "Docs")), ["Numbers.txt"]);
    // The second (twice): README.TXT changed, Docs/second.txt added.
    for folder in [&folders[1], &folders[2]] {
        assert_eq!(
            read(&vfs, &file(folder, "README.TXT")),
            b"the second state\n"
        );
        assert_eq!(
            names(&vfs, &file(folder, "Docs")),
            ["Numbers.txt", "second.txt"]
        );
        assert_eq!(
            read(&vfs, &file(folder, "Docs/second.txt")),
            b"written after the first snapshot\n"
        );
        assert_eq!(
            read(&vfs, &file(folder, "Docs/Numbers.txt")),
            read(
                &vfs,
                &at(&container, &format!("{PARTITION}/Docs/Numbers.txt"))
            )
        );
    }
    assert!(
        vfs.stat(&file(&folders[0], "CURRENT.TXT")).is_err(),
        "only in the current state"
    );
}

#[test]
fn snapshots_of_an_overlay_read_through_its_backing_file() {
    let dir = folder();
    let vfs = ArchiveVfs::default();
    let container = Location::local(dir.path().join("qcow2-internal-overlay.qcow2"));
    let folders = snapshot_folders(&vfs, &container);
    assert_eq!(folders.len(), 1, "{folders:?}");
    assert!(folders[0].starts_with("overlay ("));
    let file = |path: &str| {
        at(
            &container,
            &format!("Snapshots/{}/{PARTITION}/{path}", folders[0]),
        )
    };
    assert_eq!(read(&vfs, &file("README.TXT")), b"the second state\n");
    // Numbers.txt is in the backing file only.
    assert_eq!(
        read(&vfs, &file("Docs/Numbers.txt")),
        read(
            &vfs,
            &at(&container, &format!("{PARTITION}/Docs/Numbers.txt"))
        )
    );
    assert_eq!(read(&vfs, &file("Docs/Numbers.txt")).len(), 1100 * 67);
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|n| u8::try_from((n * 7 + n / 251) % 251).unwrap())
        .collect()
}

/// Writing into the current state copies the clusters it shares with the
/// snapshots first: every snapshot keeps its bytes and the image stays
/// consistent; the snapshot folders themselves are read-only.
#[test]
fn writes_change_the_current_state_and_keep_the_snapshots() {
    for name in ["qcow2-internal.qcow2", "qcow2-internal-overlay.qcow2"] {
        let dir = folder();
        let path = dir.path().join(name);
        let before = snapshot_bytes(&path);
        let container = Location::local(&path);
        let data = pattern(200_000);
        {
            let vfs = ArchiveVfs::default();
            // README.TXT is shared with no snapshot, Numbers.txt with all.
            let file = at(&container, &format!("{PARTITION}/Docs/Numbers.txt"));
            let mut writer = vfs
                .open_write(&file, WriteOpts)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            writer.write_all(&data).unwrap();
            writer.flush().unwrap();
        }
        let vfs = ArchiveVfs::default();
        assert!(
            read(
                &vfs,
                &at(&container, &format!("{PARTITION}/Docs/Numbers.txt"))
            ) == data,
            "{name}"
        );
        assert!(snapshot_bytes(&path) == before, "{name}: snapshots kept");
        let image = fs::read(&path).unwrap();
        assert_eq!(
            qcow2_check::check(&image),
            qcow2_check::Check::default(),
            "{name}"
        );
        for folder in snapshot_folders(&vfs, &container) {
            let numbers = at(
                &container,
                &format!("Snapshots/{folder}/{PARTITION}/Docs/Numbers.txt"),
            );
            assert_eq!(read(&vfs, &numbers).len(), 1100 * 67, "{name}: {folder}");
            let error = match vfs.open_write(&numbers, WriteOpts) {
                Err(error) => error.to_string(),
                Ok(mut writer) => writer
                    .write_all(b"no")
                    .and_then(|()| writer.flush())
                    .expect_err("refused")
                    .to_string(),
            };
            assert!(
                error.contains("Snapshots of a disk image are read-only"),
                "{name}: {error}"
            );
        }
        if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
            let target = Path::new(&keep).join("snapshots");
            fs::create_dir_all(&target).unwrap();
            for file in FILES {
                fs::copy(dir.path().join(file), target.join(file)).unwrap();
            }
        }
    }
}

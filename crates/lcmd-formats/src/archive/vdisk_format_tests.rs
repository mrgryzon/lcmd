//! Lazy indexing of disk images: partitions are scanned when first entered.
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::archive::ArchiveVfs;
use crate::archive::fat::test_builder::FatBuilder;
use crate::archive::vdisk::VolumeProbe;
use crate::archive::vdisk::test_builder::MbrDisk;
use crate::config::ArchivesConfig;
use crate::entry::EntryKind;
use crate::location::ArchivePath;
use crate::vfs::{CancelToken, Vfs};
use crate::{VfsError, entry::Entry};

/// The FAT driver, counting how often a file system is opened.
struct CountingFat {
    opens: AtomicUsize,
}

fn fat() -> &'static dyn FsDriver {
    vdisk::FILE_SYSTEMS[0]
}

impl FsDriver for CountingFat {
    fn id(&self) -> &'static str {
        "counting-fat"
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        fat().identify(probe)
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        fat().open(volume, len)
    }

    fn traits(&self) -> FsTraits {
        fat().traits()
    }

    fn properties(&self) -> &'static [&'static str] {
        fat().properties()
    }
}

static LAZY: CountingFat = CountingFat {
    opens: AtomicUsize::new(0),
};
static LAZY_DRIVERS: [&dyn FsDriver; 1] = [&LAZY];
static LIMITED: CountingFat = CountingFat {
    opens: AtomicUsize::new(0),
};
static LIMITED_DRIVERS: [&dyn FsDriver; 1] = [&LIMITED];

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(
    vfs: &ArchiveVfs,
    location: &Location,
    cancel: &CancelToken,
) -> Result<Vec<String>, VfsError> {
    let mut all: Vec<Entry> = Vec::new();
    vfs.read_dir(location, cancel, &mut |chunk| all.extend(chunk))?;
    let mut names: Vec<String> = all
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

/// A volume whose root folder holds an unsafe 8.3 name: it is recognised as
/// FAT, and its scan fails.
fn damaged_floppy() -> Vec<u8> {
    let mut bytes = FatBuilder::floppy()
        .file("GOOD.TXT", b"good")
        .file("BAD.TXT", b"bad")
        .build()
        .bytes;
    let at = bytes
        .windows(11)
        .position(|window| window == b"BAD     TXT")
        .unwrap();
    bytes[at..at + 3].copy_from_slice(b"B/D");
    bytes
}

fn ext4() -> Vec<u8> {
    let mut bytes = vec![0_u8; 64 * 1024];
    bytes[1080..1082].copy_from_slice(&[0x53, 0xEF]);
    bytes[1024 + 0x60] = 0x40;
    bytes
}

fn write_disk(dir: &Path, first: &[u8], second: &[u8]) -> Location {
    let disk = MbrDisk::new()
        .primary(0x01, 2048, first)
        .primary(0x01, 8192, second)
        .primary(0x83, 16384, &ext4())
        .build()
        .bytes;
    let path = dir.join("disk.img");
    std::fs::write(&path, disk).unwrap();
    Location::local(&path)
}

const FIRST: &str = "Partition 1 – FAT12 – 1.41 MiB";
const SECOND: &str = "Partition 2 – FAT12 – 1.41 MiB";

fn counting_vfs(config: ArchivesConfig, drivers: &'static [&'static dyn FsDriver]) -> ArchiveVfs {
    ArchiveVfs::new(config).with_format(Arc::new(DiskFormat::with_file_systems(
        ContainerKind::RAW,
        drivers,
    )))
}

#[test]
fn partitions_are_scanned_when_first_entered() {
    let dir = tempfile::tempdir().unwrap();
    let first = FatBuilder::floppy()
        .file("README.TXT", b"hello")
        .file("Docs/Notes.txt", b"notes")
        .build()
        .bytes;
    let container = write_disk(dir.path(), &first, &damaged_floppy());
    let vfs = counting_vfs(ArchivesConfig::default(), &LAZY_DRIVERS);
    let opens = || LAZY.opens.load(Ordering::SeqCst);
    let cancel = CancelToken::default();
    // The partition list opens no file system, not even the damaged one.
    assert_eq!(
        list(&vfs, &at(&container, ""), &cancel).unwrap(),
        [FIRST, SECOND, "Partition 3 – ext4 – 64 KiB"]
    );
    assert_eq!(opens(), 0);
    // Nor does looking at a partition folder.
    assert_eq!(
        vfs.stat(&at(&container, FIRST)).unwrap().kind,
        EntryKind::Dir
    );
    assert_eq!(opens(), 0);
    // A cancelled listing of a partition keeps nothing.
    let cancelled = CancelToken::default();
    cancelled.cancel();
    assert!(matches!(
        list(&vfs, &at(&container, FIRST), &cancelled),
        Err(VfsError::Cancelled)
    ));
    assert_eq!(opens(), 0);
    // Entering it scans it, once.
    assert_eq!(
        list(&vfs, &at(&container, FIRST), &cancel).unwrap(),
        ["Docs", "README.TXT"]
    );
    assert_eq!(opens(), 1);
    assert_eq!(
        list(&vfs, &at(&container, &format!("{FIRST}/Docs")), &cancel).unwrap(),
        ["Notes.txt"]
    );
    let mut text = String::new();
    vfs.open_read(&at(&container, &format!("{FIRST}/Docs/Notes.txt")))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "notes");
    assert_eq!(opens(), 1);
    // The damaged partition fails with the reason once scanned; the others
    // stay readable.
    let error = list(&vfs, &at(&container, SECOND), &cancel)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("damaged") && error.contains("unsafe name"),
        "{error}"
    );
    assert_eq!(opens(), 2);
    assert!(list(&vfs, &at(&container, SECOND), &cancel).is_err());
    assert!(
        vfs.stat(&at(&container, &format!("{SECOND}/GOOD.TXT")))
            .is_err()
    );
    assert_eq!(opens(), 2, "the failure is kept with the index");
    assert_eq!(
        list(&vfs, &at(&container, FIRST), &cancel).unwrap().len(),
        2
    );
    assert_eq!(list(&vfs, &at(&container, ""), &cancel).unwrap().len(), 3);
    // A path straight into a partition not entered yet scans it (session
    // restore opens such paths).
    let fresh = counting_vfs(ArchivesConfig::default(), &LAZY_DRIVERS);
    let entry = fresh
        .stat(&at(&container, &format!("{FIRST}/README.TXT")))
        .unwrap();
    assert_eq!(entry.size, Some(5));
    assert_eq!(opens(), 3);
    // Traits come from the partition's file system.
    assert_eq!(
        fresh.info(&at(&container, FIRST)).traits,
        vdisk::fat_traits()
    );
}

#[test]
fn the_entry_limit_counts_each_partition_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let small = FatBuilder::floppy()
        .file("A.TXT", b"a")
        .file("B.TXT", b"b")
        .build()
        .bytes;
    let large = FatBuilder::floppy()
        .file("A.TXT", b"a")
        .file("B.TXT", b"b")
        .file("C.TXT", b"c")
        .file("D.TXT", b"d")
        .build()
        .bytes;
    let container = write_disk(dir.path(), &small, &large);
    let config = ArchivesConfig {
        max_entries: 3,
        ..ArchivesConfig::default()
    };
    let vfs = counting_vfs(config, &LIMITED_DRIVERS);
    let cancel = CancelToken::default();
    assert_eq!(list(&vfs, &at(&container, ""), &cancel).unwrap().len(), 3);
    assert_eq!(
        list(&vfs, &at(&container, FIRST), &cancel).unwrap(),
        ["A.TXT", "B.TXT"]
    );
    let error = list(&vfs, &at(&container, SECOND), &cancel)
        .unwrap_err()
        .to_string();
    assert!(error.contains("limit"), "{error}");
    assert_eq!(LIMITED.opens.load(Ordering::SeqCst), 2);
}

/// A differencing image (the synthetic test container) over a raw disk:
/// its files are the parent's, a change lands in the child only, and the
/// parent itself cannot be changed while the child names it.
#[test]
fn differencing_images_read_and_write_through_their_parent() {
    use crate::archive::vdisk::parent::tests::{TDIF, TEST_CONTAINERS, Tdif};
    let dir = tempfile::tempdir().unwrap();
    let floppy = FatBuilder::floppy()
        .file("README.TXT", b"hello")
        .build()
        .bytes;
    let base = MbrDisk::new().primary(0x01, 2048, &floppy).build().bytes;
    std::fs::write(dir.path().join("base.img"), &base).unwrap();
    Tdif::new(base.len() as u64, 64 * 1024)
        .parent("base.img", 0)
        .write(&dir.path().join("child.tdif"));
    let vfs = ArchiveVfs::new(ArchivesConfig::default()).with_format(Arc::new(
        DiskFormat::new(TDIF).with_parents(&TEST_CONTAINERS),
    ));
    let child = Location::local(dir.path().join("child.tdif"));
    let cancel = CancelToken::default();
    let partition = "Partition 1 – FAT12 – 1.41 MiB";
    assert_eq!(list(&vfs, &at(&child, ""), &cancel).unwrap(), [partition]);
    assert_eq!(
        list(&vfs, &at(&child, partition), &cancel).unwrap(),
        ["README.TXT"]
    );
    vfs.create_dir(&at(&child, &format!("{partition}/New")))
        .unwrap();
    assert!(
        std::fs::read(dir.path().join("base.img")).unwrap() == base,
        "the parent keeps its bytes"
    );
    let fresh = ArchiveVfs::new(ArchivesConfig::default()).with_format(Arc::new(
        DiskFormat::new(TDIF).with_parents(&TEST_CONTAINERS),
    ));
    assert_eq!(
        list(&fresh, &at(&child, partition), &cancel).unwrap(),
        ["New", "README.TXT"]
    );
    // The parent cannot be changed: the child would break.
    let raw = ArchiveVfs::new(ArchivesConfig::default()).with_format(Arc::new(
        DiskFormat::new(ContainerKind::RAW).with_parents(&TEST_CONTAINERS),
    ));
    let parent = Location::local(dir.path().join("base.img"));
    assert_eq!(
        list(&raw, &at(&parent, partition), &cancel).unwrap(),
        ["README.TXT"]
    );
    let error = raw
        .create_dir(&at(&parent, &format!("{partition}/Other")))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("This image is the parent of child.tdif"),
        "{error}"
    );
    assert!(std::fs::read(dir.path().join("base.img")).unwrap() == base);
    // A child another program makes after the first write is noticed by the
    // writer kept open for the next one.
    let image = dir.path().join("later.img");
    std::fs::write(&image, &base).unwrap();
    let later = Location::local(image.clone());
    raw.create_dir(&at(&later, &format!("{partition}/First")))
        .unwrap();
    let written = std::fs::read(&image).unwrap();
    Tdif::new(base.len() as u64, 64 * 1024)
        .parent("later.img", 0)
        .write(&dir.path().join("later-child.tdif"));
    let error = raw
        .create_dir(&at(&later, &format!("{partition}/Second")))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("This image is the parent of later-child.tdif"),
        "{error}"
    );
    assert!(std::fs::read(&image).unwrap() == written, "unchanged");
    // A missing parent is diagnosed.
    std::fs::rename(dir.path().join("base.img"), dir.path().join("moved.img")).unwrap();
    let gone = ArchiveVfs::new(ArchivesConfig::default()).with_format(Arc::new(
        DiskFormat::new(TDIF).with_parents(&TEST_CONTAINERS),
    ));
    let Err(VfsError::InvalidArchive { diagnosis, .. }) = list(&gone, &at(&child, ""), &cancel)
    else {
        panic!("opened without its parent");
    };
    let diagnosis = diagnosis.expect("a diagnosis");
    assert_eq!(diagnosis.title(), "Parent image missing");
}

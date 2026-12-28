//! QCOW2 overlays and external data files below the archive layer: the
//! qemu-made chain fixtures read through their backing files, corrupted
//! overlays (header, backing file name, header extensions, tables) never
//! panic, writes into overlays that fail at every point leave the image
//! consistent (but for leaks), the backing files unchanged and the FAT
//! volume safe to change, and images with a data file are not written.
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::super::device::{DiskWriter, ImageFile, PartitionDevice};
use super::super::filesystem::{FsDriver, ScanLimits};
use super::super::{DiskImage, FILE_SYSTEMS, test_fixtures};
use super::*;
use crate::archive::fat::write::{FatWriteError, FatWriter, UnsafeVolume};
use crate::archive::fat::{FatError, FatVolume, Limits};
use crate::archive::writable::FileWrite;
use crate::vfs::CancelToken;

#[path = "../../../tests/support/qcow2_check.rs"]
mod qcow2_check;

/// The files of the chain fixtures the images below need.
const CHAIN_FILES: &[&str] = &[
    "chain-base.img",
    "chain-base.qcow2",
    "chain-mid.qcow2",
    "chain-top.qcow2",
    "chain-sub.qcow2",
    "chain-ext.qcow2",
    "chain-ext.img",
    "chain-data.qcow2",
    "chain-data.raw",
    "chain-raw.qcow2",
];

/// The overlays and images with a data file.
const CHAIN_TOPS: &[&str] = &[
    "chain-top.qcow2",
    "chain-sub.qcow2",
    "chain-ext.qcow2",
    "chain-data.qcow2",
    "chain-raw.qcow2",
];

/// The chain fixtures in a temporary folder.
fn chain_folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in CHAIN_FILES {
        std::fs::write(dir.path().join(name), test_fixtures::vdisk(name)).unwrap();
    }
    dir
}

fn be32_at(bytes: &[u8], at: usize) -> usize {
    usize::try_from(be32(bytes, at)).unwrap()
}

fn be64_at(bytes: &[u8], at: usize) -> usize {
    usize::try_from(be64(bytes, at)).unwrap()
}

/// The ranges (start, length) of a QCOW2 image worth corrupting: the start
/// of the header cluster (header, extensions, backing file name), the L1
/// table and the L2 tables.
fn table_ranges(bytes: &[u8]) -> Vec<(usize, usize)> {
    let cluster = 1_usize << be32(bytes, 20);
    let l1 = be64_at(bytes, 40);
    let entries = be32_at(bytes, 36);
    let mut ranges = vec![(0, 1024), (l1, entries * 8)];
    for slot in 0..entries {
        let l2 = be64_at(bytes, l1 + slot * 8) & 0x00FF_FFFF_FFFF_FE00;
        if l2 != 0 && l2 + cluster <= bytes.len() {
            ranges.push((l2, cluster));
        }
    }
    ranges
}

/// The disk of the local image `path`, its chain resolved.
fn open_chain(path: &Path) -> Result<Disk, DiskError> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let siblings = Siblings::of(path);
    let disk = open(&mut file, len, siblings.as_ref())?;
    let chain = parent::resolve(
        &disk,
        Some(path),
        super::super::CONTAINERS,
        &CancelToken::default(),
    )?;
    Ok(parent::assemble(disk, chain))
}

/// Opens the local image `path` with its chain and reads its whole disk:
/// how many bytes, or the error.
fn read_chain(path: &Path) -> Result<usize, String> {
    let disk = open_chain(path).map_err(|error| error.to_string())?;
    let mut reader = disk.reader(std::fs::File::open(path).unwrap());
    let mut buffer = vec![0; 1 << 16];
    let mut total = 0;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(total),
            Ok(count) => total += count,
            Err(error) => return Err(error.to_string()),
        }
        assert!(total as u64 <= disk.size);
    }
}

#[test]
fn chain_fixtures_read_through_their_backing_files() {
    let dir = chain_folder();
    for name in CHAIN_TOPS {
        assert_eq!(read_chain(&dir.path().join(name)), Ok(4 << 20), "{name}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Corrupted overlays and images with an external data file (header,
    /// backing file name, header extensions, L1 and L2 tables) give an error
    /// or a disk, never a panic or a read past the disk.
    #[test]
    fn corrupted_qcow2_overlays_never_panic(
        index in 0_usize..CHAIN_TOPS.len(),
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let dir = chain_folder();
        let name = CHAIN_TOPS[index];
        let mut bytes = test_fixtures::vdisk(name);
        let ranges = table_ranges(&bytes);
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            bytes[start + at.index(len)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        let _ = read_chain(&path);
    }
}

/// Writes and syncs of an image fail once `left` of them were made.
#[derive(Clone, Debug)]
struct Budget {
    left: Arc<Mutex<usize>>,
    made: Arc<AtomicUsize>,
}

impl Budget {
    fn new(left: usize) -> Self {
        Self {
            left: Arc::new(Mutex::new(left)),
            made: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn spend(&self) -> io::Result<()> {
        self.made.fetch_add(1, Ordering::SeqCst);
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        match left.checked_sub(1) {
            Some(rest) => {
                *left = rest;
                Ok(())
            }
            None => Err(io::Error::other("interrupted")),
        }
    }
}

/// A file in memory whose writes and syncs spend the [`Budget`]; clones
/// share the bytes and keep their own position.
#[derive(Clone, Debug)]
struct Failing {
    bytes: Arc<Mutex<Vec<u8>>>,
    position: u64,
    budget: Budget,
}

impl Failing {
    fn new(bytes: Vec<u8>, budget: &Budget) -> Self {
        Self {
            bytes: Arc::new(Mutex::new(bytes)),
            position: 0,
            budget: budget.clone(),
        }
    }

    fn contents(&self) -> Vec<u8> {
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Read for Failing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        let start = usize::try_from(self.position).unwrap().min(bytes.len());
        let count = buffer.len().min(bytes.len() - start);
        buffer[..count].copy_from_slice(&bytes[start..start + count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Failing {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let len = self
            .bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len() as u64;
        self.position = match from {
            SeekFrom::Start(at) => at,
            SeekFrom::End(delta) => len.checked_add_signed(delta).unwrap(),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta).unwrap(),
        };
        Ok(self.position)
    }
}

impl Write for Failing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.budget.spend()?;
        let mut bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        let start = usize::try_from(self.position).unwrap();
        let end = start + buffer.len();
        if bytes.len() < end {
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(buffer);
        self.position = end as u64;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Failing {
    fn sync(&mut self) -> io::Result<()> {
        self.budget.spend()
    }
}

/// The image `name` of the chain folder `dir` after writing a file of
/// `size` bytes into its FAT partition, interrupted after `budget` writes
/// and syncs: the image's bytes, whether it completed, and how many writes
/// and syncs it made.
fn write_interrupted(dir: &Path, name: &str, size: usize, budget: usize) -> (Vec<u8>, bool, usize) {
    let path = dir.join(name);
    let disk = open_chain(&path).unwrap();
    let budget = Budget::new(budget);
    let image = Failing::new(std::fs::read(&path).unwrap(), &budget);
    let len = image.contents().len() as u64;
    let (opened, _) = DiskImage::from_disk(image.clone(), QCOW2, disk, FILE_SYSTEMS).unwrap();
    let volume = opened
        .volumes
        .iter()
        .find(|volume| volume.file_system.name() == Some("FAT12"))
        .unwrap()
        .clone();
    let run = || -> Result<(), String> {
        let writer = DiskWriter::open(Box::new(image.clone()), len, &opened.disk)
            .map_err(|e| e.to_string())?;
        let device = PartitionDevice::new(Arc::new(Mutex::new(writer)), volume.region)
            .map_err(|e| e.to_string())?;
        let mut fat = super::super::fat_fs::FatDriver
            .open_writer(
                Box::new(device),
                volume.region.len,
                ScanLimits {
                    max_entries: 10_000,
                    max_depth: 32,
                },
                &CancelToken::default(),
            )
            .map_err(|error| error.to_string())?;
        let bytes: Vec<u8> = (0..size).map(|n| u8::try_from(n % 251).unwrap()).collect();
        fat.write_file(
            "NEW.BIN",
            &mut bytes.as_slice(),
            Some(size as u64),
            FileWrite {
                now: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                overwrite: false,
            },
            &CancelToken::default(),
        )
        .map_err(|error| error.to_string())?;
        fat.sync().map_err(|error| error.to_string())
    };
    let done = run().is_ok();
    (image.contents(), done, budget.made.load(Ordering::SeqCst))
}

/// The FAT partition of the image `name` of `dir` (with its chain) is
/// readable, and safe to change or refused for FAT copies that differ.
fn assert_fat_readable(dir: &Path, name: &str, label: &str) {
    let path = dir.join(name);
    let disk = open_chain(&path).unwrap_or_else(|error| panic!("{label}: {error}"));
    let file = std::fs::File::open(&path).unwrap();
    let (image, mut reader) = DiskImage::from_disk(file, QCOW2, disk, FILE_SYSTEMS)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    let volume = image
        .volumes
        .iter()
        .find(|volume| volume.file_system.name() == Some("FAT12"))
        .unwrap_or_else(|| panic!("{label}: no FAT volume"));
    let mut partition = vec![0; usize::try_from(volume.region.len).unwrap()];
    reader.seek(SeekFrom::Start(volume.region.offset)).unwrap();
    reader
        .read_exact(&mut partition)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    let cancel = CancelToken::default();
    let region = crate::archive::fat::Region::whole(volume.region.len);
    let mut cursor = Cursor::new(partition);
    let fat = FatVolume::open(&mut cursor, region, false)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    fat.scan(&mut cursor, Limits::default(), &cancel, &mut |_| {
        Ok::<(), FatError>(())
    })
    .unwrap_or_else(|error| panic!("{label}: {error}"));
    match FatWriter::open(cursor, region, false, Limits::default(), &cancel) {
        Ok(mut writer) => {
            writer
                .check(&cancel)
                .unwrap_or_else(|error| panic!("{label}: {error}"));
        }
        Err(FatWriteError::Unsafe(UnsafeVolume::FatCopiesDiffer)) => {}
        Err(error) => panic!("{label}: {error}"),
    }
}

/// Writes into overlays (`chain-sub.qcow2`: subclusters, its other ones
/// read through the backing file; `chain-mid.qcow2`, over another overlay),
/// interrupted after every number of writes and syncs: the image stays
/// consistent but for leaks, the backing files keep their bytes, and the
/// FAT volume stays readable.
#[test]
fn interrupted_writes_into_overlays_leave_them_consistent() {
    for name in ["chain-sub.qcow2", "chain-mid.qcow2"] {
        let dir = chain_folder();
        let backing: Vec<Vec<u8>> = ["chain-base.qcow2", "chain-base.img"]
            .iter()
            .map(|file| std::fs::read(dir.path().join(file)).unwrap())
            .collect();
        let (image, done, total) = write_interrupted(dir.path(), name, 100_000, usize::MAX);
        assert!(done, "{name}");
        assert!(total > 10, "{name}: {total} writes");
        assert_eq!(
            qcow2_check::check(&image),
            qcow2_check::Check::default(),
            "{name}"
        );
        for budget in (0..total).step_by(3) {
            let dir = chain_folder();
            let label = format!("{name}: interrupted after {budget} of {total} writes");
            let (image, done, _) = write_interrupted(dir.path(), name, 100_000, budget);
            assert!(!done, "{label}");
            let check = qcow2_check::check(&image);
            assert!(check.errors.is_empty(), "{label}: {check:?}");
            std::fs::write(dir.path().join(name), &image).unwrap();
            assert_fat_readable(dir.path(), name, &label);
            for (file, bytes) in ["chain-base.qcow2", "chain-base.img"].iter().zip(&backing) {
                assert!(
                    std::fs::read(dir.path().join(file)).unwrap() == *bytes,
                    "{label}: {file} kept"
                );
            }
        }
        // Complete: the written file reads back.
        std::fs::write(dir.path().join(name), &image).unwrap();
        assert_fat_readable(dir.path(), name, name);
    }
}

/// Images with an external data file (`chain-ext.qcow2`, an overlay too,
/// and `chain-data.qcow2`, with a raw data file) are read-only with the
/// reason, and a writer refuses them before it writes or syncs anything.
#[test]
fn images_with_a_data_file_are_not_written() {
    for name in ["chain-ext.qcow2", "chain-data.qcow2"] {
        let dir = chain_folder();
        let path = dir.path().join(name);
        let disk = open_chain(&path).unwrap();
        assert!(
            matches!(disk.write_support(), WriteSupport::ReadOnly(reason) if reason == DATA_FILE_WRITE_MESSAGE),
            "{name}"
        );
        let budget = Budget::new(usize::MAX);
        let image = Failing::new(std::fs::read(&path).unwrap(), &budget);
        let len = image.contents().len() as u64;
        let error = DiskWriter::open(Box::new(image.clone()), len, &disk).unwrap_err();
        assert!(
            error.to_string().contains("external data file"),
            "{name}: {error}"
        );
        assert_eq!(budget.made.load(Ordering::SeqCst), 0, "{name}");
    }
}

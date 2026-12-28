//! Reads needed to list a partition of a disk image on slow storage.
//!
//! On a network share every small read of the image file is a round trip, and
//! a partition is scanned whole when it is first listed. A test backend
//! (`test:///<path>`, as in `remote_archive.rs`) serves the image from a local
//! file and counts the read calls, bytes and seeks the disk image reader makes
//! on it; it can sleep per read to simulate the round trip.
//!
//! The ext3 partition is made at test time with `mke2fs -d` from a generated
//! tree (nothing large is committed); the tests do nothing where `mke2fs` is
//! missing. Environment, for measurements: `LCMD_SCAN_FILES` (files in the
//! tree, default 4000) and `LCMD_SCAN_LATENCY_US` (sleep per read, default 0);
//! run with `--nocapture` to see the numbers.
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;

use std::fmt::Write as _;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::{ReadSeek, VfsRegistry, WriteOpts};
use lcmd_core::{CancelToken, Entry, Location, Vfs, VfsCaps, VfsError};
use vdisk_builder::MbrDisk;

/// What the image reader asked of the image file.
#[derive(Default)]
struct Counters {
    reads: AtomicU64,
    bytes: AtomicU64,
    seeks: AtomicU64,
}

impl Counters {
    fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.reads.load(Ordering::SeqCst),
            self.bytes.load(Ordering::SeqCst),
            self.seeks.load(Ordering::SeqCst),
        )
    }
}

struct Counted {
    file: std::fs::File,
    counters: Arc<Counters>,
    latency: Duration,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !self.latency.is_zero() {
            std::thread::sleep(self.latency);
        }
        let count = self.file.read(buffer)?;
        self.counters.reads.fetch_add(1, Ordering::SeqCst);
        self.counters
            .bytes
            .fetch_add(count as u64, Ordering::SeqCst);
        Ok(count)
    }
}

impl Seek for Counted {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.counters.seeks.fetch_add(1, Ordering::SeqCst);
        self.file.seek(from)
    }
}

struct Slow {
    counters: Arc<Counters>,
    latency: Duration,
}

fn local(location: &Location) -> Result<Location, VfsError> {
    match location {
        Location::Remote { uri } => uri
            .strip_prefix("test://")
            .map(Location::local)
            .ok_or(VfsError::Unsupported),
        _ => Err(VfsError::Unsupported),
    }
}

impl Vfs for Slow {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }
    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        lcmd_core::LocalVfs.stat(&local(location)?)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let Location::Local(path) = local(location)? else {
            return Err(VfsError::Unsupported);
        };
        Ok(Box::new(Counted {
            file: std::fs::File::open(&path).map_err(|source| VfsError::Io {
                location: path.display().to_string(),
                source,
            })?,
            counters: self.counters.clone(),
            latency: self.latency,
        }))
    }
    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn has_mke2fs() -> bool {
    Command::new("mke2fs")
        .arg("-V")
        .output()
        .is_ok_and(|out| out.status.success() || !out.stderr.is_empty())
}

/// Folders of the aged tree (besides `big` and `lost+found`).
const FOLDERS: u64 = 200;
/// Files of the folder `big`: its block map needs an indirect block.
const BIG: u64 = 3000;

/// The folder file `index` is written to: scattered but deterministic.
fn folder_of(index: u64) -> u64 {
    (index.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) % FOLDERS
}

/// An ext3 file system with `files` small files that look aged: they are
/// written scattered over [`FOLDERS`] folders, so the inodes of one folder
/// lie far apart in the inode table (a system that was installed, updated
/// and cleaned for years looks like this), and the folder `big` holds
/// [`BIG`] files. Made by `mke2fs` and `debugfs`.
fn ext3(dir: &Path, files: u64) -> Vec<u8> {
    let image = dir.join("ext3.img");
    let payload = dir.join("payload");
    std::fs::write(&payload, b"small file\n").unwrap();
    let total = files + BIG;
    let megabytes = total * 6 / 1024 + 64;
    let inodes = total + FOLDERS + 4096;
    let status = Command::new("mke2fs")
        .args(["-q", "-F", "-t", "ext3", "-b", "4096", "-I", "256", "-N"])
        .arg(inodes.to_string())
        .arg(&image)
        .arg(format!("{megabytes}M"))
        .status()
        .unwrap();
    assert!(status.success());
    let mut script = String::new();
    for folder in 0..FOLDERS {
        writeln!(script, "mkdir /dir{folder:04}").unwrap();
    }
    script.push_str("mkdir /big\n");
    for index in 0..BIG {
        writeln!(script, "write {} /big/file{index:05}", payload.display()).unwrap();
    }
    for index in 0..files {
        writeln!(
            script,
            "write {} /dir{:04}/file{index:06}.txt",
            payload.display(),
            folder_of(index)
        )
        .unwrap();
    }
    let commands = dir.join("commands");
    std::fs::write(&commands, script).unwrap();
    let output = Command::new("debugfs")
        .arg("-w")
        .arg("-f")
        .arg(&commands)
        .arg(&image)
        .output()
        .unwrap();
    assert!(output.status.success());
    std::fs::read(image).unwrap()
}

enum Container {
    Raw,
    DynamicVhd,
}

/// The disk of a swap partition and the ext3 partition, as an old Linux
/// installation has, in `container`.
fn write_image(dir: &Path, container: &Container, volume: &[u8]) -> PathBuf {
    let swap = vec![0_u8; 1 << 20];
    let disk = MbrDisk::new()
        .primary(0x82, 63, &swap)
        .primary(0x83, 4096, volume)
        .build()
        .bytes;
    let (name, bytes) = match container {
        Container::Raw => ("disk.img", disk),
        Container::DynamicVhd => ("disk.vhd", vdisk_builder::vhd_dynamic(&disk, 2 << 20).bytes),
    };
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn names(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })
    .unwrap();
    all.iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

/// Lists the root of the ext3 partition of `image` and returns the reads of
/// opening the disk, of the scan, and the entries of the partition root.
/// Reads, bytes and seeks.
type Reads = (u64, u64, u64);

fn list(image: &Path, label: &str) -> (Reads, Reads, Vec<String>) {
    let counters = Arc::new(Counters::default());
    let latency = Duration::from_micros(env_number("LCMD_SCAN_LATENCY_US", 0));
    let registry = VfsRegistry::default();
    registry.register_scheme(
        "test",
        Arc::new(Slow {
            counters: counters.clone(),
            latency,
        }),
    );
    let image = Location::Remote {
        uri: format!("test://{}", image.display()),
    };
    let archives = registry.resolve(&at(&image, ""));
    let started = Instant::now();
    let partitions = names(archives.as_ref(), &at(&image, ""));
    let opened = counters.snapshot();
    let opened_in = started.elapsed();
    let ext = partitions
        .iter()
        .find(|name| name.contains("ext3"))
        .unwrap_or_else(|| panic!("no ext3 partition in {partitions:?}"));
    let started = Instant::now();
    let root = names(archives.as_ref(), &at(&image, ext));
    let scanned_in = started.elapsed();
    let total = counters.snapshot();
    let scan = (total.0 - opened.0, total.1 - opened.1, total.2 - opened.2);
    eprintln!(
        "{label}: open {} reads, {} bytes, {} seeks, {opened_in:?}; \
         partition {} reads, {} bytes, {} seeks, {scanned_in:?}",
        opened.0, opened.1, opened.2, scan.0, scan.1, scan.2,
    );
    (opened, scan, root)
}

fn check_root(root: &[String]) {
    let mut expected: Vec<String> = (0..FOLDERS)
        .map(|folder| format!("dir{folder:04}"))
        .collect();
    expected.push("big".into());
    expected.push("lost+found".into());
    let mut root = root.to_vec();
    root.sort();
    expected.sort();
    assert_eq!(root, expected);
}

fn run(container: &Container, label: &str) {
    if !has_mke2fs() {
        eprintln!("{label}: mke2fs is not installed, skipped");
        return;
    }
    let files = env_number("LCMD_SCAN_FILES", 4000);
    let dir = tempfile::tempdir().unwrap();
    let volume = ext3(dir.path(), files);
    let image = write_image(dir.path(), container, &volume);
    drop(volume);
    let (opened, scan, root) = list(&image, label);
    check_root(&root);
    // The disk is opened with a handful of reads (partition table, BAT,
    // first bytes of each partition).
    assert!(opened.0 < 20, "opening the disk: {opened:?}");
    // Large sequential reads of the inode tables and folders, not one read
    // per 4 KiB block (before the read-ahead: 0.33 reads per file).
    assert!(
        scan.0 < 60 + files / 250,
        "{} reads for {files} files",
        scan.0
    );
}

#[test]
fn listing_an_ext_partition_of_a_raw_image_takes_few_reads() {
    run(&Container::Raw, "raw");
}

#[test]
fn listing_an_ext_partition_of_a_dynamic_vhd_takes_few_reads() {
    run(&Container::DynamicVhd, "dynamic VHD");
}

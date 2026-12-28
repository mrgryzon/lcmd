//! Property tests of the container, partition, bare ext volume, NTFS, LVM2,
//! `SquashFS` (also in an `AppImage`), XFS and Btrfs
//! multi-device parsers, and of the Btrfs extended attribute items and the XFS
//! metadata (their blocks resigned after the damage), on damaged copies of the real
//! fixtures (`fixtures/vdisk/`, see its README): random bytes (also
//! "interesting" values such as 0, 1, `0x7FFF_FFFF` and all ones, in 1, 2, 4
//! and 8-byte fields) replace content in the headers and tables of an image, and the
//! image may be cut short (the other device images of a Btrfs file system and
//! the other PVs of a volume group stay undamaged beside it). Each damaged
//! image is opened as a disk and read, then browsed through `ArchiveVfs`:
//! every folder is listed and the start of every file is read. Images whose
//! first change parses more (the refcount rebuild of dirty QCOW2 images,
//! and the VMDK images, whose writers parse footers, grain tables and
//! extents again) also get a change in their FAT partition, and so do the
//! bare LUKS volumes, unlocked first (their writer decrypts and encrypts the
//! sectors of a damaged payload or opens the damaged header), and so do the
//! bare `BitLocker` volumes whose conversion is complete (their writer also
//! honours the damaged metadata's moved first sectors and metadata areas;
//! fewer cases: each unlock stretches the password a million times).
//!
//! A case passes when nothing panics, errors are returned instead, the run
//! takes less than [`MAX_SECONDS`] and at most [`MAX_BYTES`] (64 MiB) more
//! are allocated than before it. The allocation limit is enforced by the
//! `cap` crate's counting global allocator (a dev-dependency, so lcmd has no
//! `unsafe` of its own here); this is why this is a test binary of its own. An
//! allocation beyond the limit fails and aborts the process with a message
//! naming its size. Cases run one at a time (`SERIAL`), so that the counter
//! belongs to the case.
//!
//! The limit is one process-wide value, so every allocation-heavy step must
//! run while it is the only thing allocating: each test holds `SERIAL` for its
//! whole body (building the targets, which zstd-decodes the fixtures, and the
//! cases), and [`check`] takes the guard as a parameter instead of locking
//! again. A test thread decoding a fixture outside the lock would count
//! against the limit of a case running in another thread, and zstd's failing
//! allocation made the fixture loader panic (a flake).
//!
//! 400 cases per parser run in the normal suite (a few seconds each in a debug
//! build); `LCMD_CORRUPTION_CASES=20000` searches much longer.
//!
//! Bugs found by these tests get deterministic regression tests next to the
//! parser (`vdisk/*_tests.rs`), not here.
#![allow(clippy::cast_possible_truncation)]

#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/vdisk_builder.rs"]
mod vdisk_builder;

use std::alloc::System;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cap::Cap;
use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk::{self, Siblings};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, EntryKind, Location, Vfs, WriteOpts};
use proptest::prelude::*;

/// Most bytes that may be allocated at the same time while a case runs.
const MAX_BYTES: usize = 64 << 20;
/// The longest a case may take.
const MAX_SECONDS: u64 = 60;
/// How long a password check of a case may derive keys before it is
/// cancelled ([`Deadline`]).
const UNLOCK_SECONDS: u64 = 15;
/// How much of the disk is read sequentially.
const DISK_READ: u64 = 16 << 20;
/// Folders, files and bytes per file visited in the archive.
const MAX_FOLDERS: usize = 200;
const MAX_FILES: usize = 150;
const FILE_BYTES: u64 = 256 << 10;

// ---------------------------------------------------------------------------
// The allocation limit.

#[global_allocator]
static ALLOCATOR: Cap<System> = Cap::new(System, usize::MAX);

static SERIAL: Mutex<()> = Mutex::new(());

/// Holds `SERIAL`; also the proof that it is held.
type Serial = MutexGuard<'static, ()>;

fn serial() -> Serial {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `body` (with `SERIAL` held) with at most [`MAX_BYTES`] more allocated
/// than at its start: an allocation beyond that fails, which aborts the test
/// process with "memory allocation of N bytes failed" (a hard but clear
/// failure); then asserts its time.
fn bounded<T>(body: impl FnOnce() -> T) -> T {
    let base = ALLOCATOR.allocated();
    ALLOCATOR.set_limit(base + MAX_BYTES).unwrap();
    let started = Instant::now();
    let result = body();
    ALLOCATOR.set_limit(usize::MAX).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(MAX_SECONDS),
        "took {:?}",
        started.elapsed()
    );
    result
}

/// A cancel token that cancels itself after a while, for password checks.
///
/// A damaged header may ask for a key derivation that lcmd's limits allow
/// (`KdfLimits`: up to 2^26 PBKDF2 rounds for each LUKS keyslot and for its
/// digest), which takes many minutes in a debug build: a run on Windows
/// waited for such a case of `damaged_luks_volumes_are_contained_when_written`
/// for over an hour. Unlocking is cancellable, so a case gives up
/// after [`UNLOCK_SECONDS`] instead; what is checked is that the parsers are
/// contained, not how long a costly but valid derivation takes.
struct Deadline {
    token: CancelToken,
    stop: Option<mpsc::Sender<()>>,
    watchdog: Option<JoinHandle<()>>,
}

impl Deadline {
    fn new() -> Self {
        let token = CancelToken::default();
        let watched = token.clone();
        let (stop, stopped) = mpsc::channel::<()>();
        let watchdog = std::thread::spawn(move || {
            if stopped.recv_timeout(Duration::from_secs(UNLOCK_SECONDS))
                == Err(RecvTimeoutError::Timeout)
            {
                watched.cancel();
            }
        });
        Self {
            token,
            stop: Some(stop),
            watchdog: Some(watchdog),
        }
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(watchdog) = self.watchdog.take() {
            let _ = watchdog.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Reading a damaged image.

/// What a run got to.
#[derive(Default)]
struct Seen {
    disk: bool,
    files: usize,
    /// Encrypted folders unlocked.
    unlocked: usize,
}

/// Opens the image as a disk and reads it, then browses it as an archive.
fn exercise(path: &Path) -> Seen {
    let mut seen = Seen::default();
    // The disk, read directly.
    if let Some(kind) = vdisk::probe_file(path)
        && let Ok(mut file) = std::fs::File::open(path)
    {
        {
            let len = file.metadata().map_or(0, |meta| meta.len());
            let siblings = Siblings::of(path);
            if let Ok(disk) = vdisk::open_disk_with(&mut file, len, kind, siblings.as_ref()) {
                seen.disk = true;
                let size = disk.size;
                let mut reader = disk.reader(file);
                let mut buffer = vec![0_u8; 64 << 10];
                let mut total = 0;
                while total < DISK_READ {
                    match reader.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => total += count as u64,
                    }
                }
                assert!(total <= size.max(DISK_READ));
                if reader
                    .seek(SeekFrom::Start(size.saturating_sub(4096)))
                    .is_ok()
                {
                    let _ = reader.read(&mut buffer);
                }
            }
        }
    }
    browse(path, &[], &mut seen);
    seen
}

/// Browses the image as an archive: every folder, the start of every file.
/// A folder that asks for a password gets each of `passwords` (the encrypted
/// folders of an ext volume).
fn browse(path: &Path, passwords: &[&str], seen: &mut Seen) {
    browse_with(&ArchiveVfs::default(), path, passwords, seen);
}

/// [`browse`] with `vfs` (holding certificates for EFS files, say).
fn browse_with(vfs: &ArchiveVfs, path: &Path, passwords: &[&str], seen: &mut Seen) {
    let cancel = CancelToken::default();
    let container = Location::local(path);
    let root = Location::Archive {
        container: Box::new(container),
        inner: ArchivePath("".into()),
    };
    let mut folders = vec![(root, 0_usize)];
    let (mut seen_folders, mut files) = (0, 0);
    while let Some((folder, depth)) = folders.pop() {
        seen_folders += 1;
        if seen_folders > MAX_FOLDERS {
            break;
        }
        let mut entries = Vec::new();
        let mut listed = vfs.read_dir(&folder, &cancel, &mut |chunk| entries.extend(chunk));
        if let Err(error) = &listed
            && let Some(problem) = error.password()
        {
            let archive = problem.archive.clone();
            for password in passwords {
                let deadline = Deadline::new();
                if vfs
                    .check_password(&archive, &Password::new(password), &deadline.token)
                    .is_ok()
                {
                    seen.unlocked += 1;
                    entries.clear();
                    listed = vfs.read_dir(&folder, &cancel, &mut |chunk| entries.extend(chunk));
                    break;
                }
            }
        }
        if listed.is_err() {
            continue;
        }
        for entry in entries.into_iter().take(400) {
            match entry.kind {
                EntryKind::Dir if depth < 8 => folders.push((entry.location, depth + 1)),
                EntryKind::File if files < MAX_FILES => {
                    files += 1;
                    seen.files += 1;
                    if let Ok(reader) = vfs.open_read(&entry.location) {
                        let mut out = Vec::new();
                        let _ = reader.take(FILE_BYTES).read_to_end(&mut out);
                    }
                    // Named streams and extended attributes (properties).
                    let _ = vfs.extended(&entry.location, &cancel);
                }
                _ => {}
            }
        }
    }
}

/// [`exercise`], then a change in the first FAT partition (a folder and a
/// file): for images whose first change runs more parsing, such as the
/// refcount rebuild of dirty QCOW2 images. Whether the change worked.
fn exercise_write(path: &Path) -> bool {
    exercise(path);
    let vfs = ArchiveVfs::default();
    let cancel = CancelToken::default();
    let at = |inner: String| Location::Archive {
        container: Box::new(Location::local(path)),
        inner: ArchivePath(inner.into()),
    };
    let mut entries = Vec::new();
    if vfs
        .read_dir(&at(String::new()), &cancel, &mut |chunk| {
            entries.extend(chunk);
        })
        .is_err()
    {
        return false;
    }
    let Some(folder) = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .find(|name| name.contains("FAT"))
    else {
        return false;
    };
    if vfs.create_dir(&at(format!("{folder}/New folder"))).is_err() {
        return false;
    }
    let Ok(mut writer) = vfs.open_write(&at(format!("{folder}/New folder/data.bin")), WriteOpts)
    else {
        return false;
    };
    let data = vec![0x5A; 100_000];
    std::io::Write::write_all(&mut writer, &data).is_ok()
        && std::io::Write::flush(&mut writer).is_ok()
}

/// [`exercise`], then the LUKS volume `path` is unlocked with the password
/// `secret` and its FAT volume (at the root) takes a folder and a file.
/// Whether the change worked.
fn exercise_luks_write(path: &Path) -> bool {
    exercise_encrypted_write(path, 30_000)
}

/// [`exercise_luks_write`] with a file of `size` bytes (any encrypted
/// volume with the password `secret`).
fn exercise_encrypted_write(path: &Path, size: usize) -> bool {
    exercise(path);
    let vfs = ArchiveVfs::default();
    let deadline = Deadline::new();
    let at = |inner: &str| Location::Archive {
        container: Box::new(Location::local(path)),
        inner: ArchivePath(inner.into()),
    };
    if vfs
        .check_password(
            &Location::local(path),
            &lcmd_vfs::secret::Password::new("secret"),
            &deadline.token,
        )
        .is_err()
        || vfs.create_dir(&at("New folder")).is_err()
    {
        return false;
    }
    let Ok(mut writer) = vfs.open_write(&at("New folder/data.bin"), WriteOpts) else {
        return false;
    };
    let data = vec![0x5A; size];
    std::io::Write::write_all(&mut writer, &data).is_ok()
        && std::io::Write::flush(&mut writer).is_ok()
}

// ---------------------------------------------------------------------------
// Fixtures and the places to damage.

fn be(bytes: &[u8], at: usize, width: usize) -> Option<u64> {
    let slice = bytes.get(at..at.checked_add(width)?)?;
    Some(
        slice
            .iter()
            .fold(0, |acc, &byte| (acc << 8) | u64::from(byte)),
    )
}

fn le(bytes: &[u8], at: usize, width: usize) -> Option<u64> {
    let slice = bytes.get(at..at.checked_add(width)?)?;
    Some(
        slice
            .iter()
            .rev()
            .fold(0, |acc, &byte| (acc << 8) | u64::from(byte)),
    )
}

type Ranges = Vec<(usize, usize)>;

/// An image file to damage, the places to damage in it, and the files that
/// lie next to it unchanged.
struct Target {
    name: String,
    bytes: Vec<u8>,
    ranges: Ranges,
    siblings: Vec<(String, Vec<u8>)>,
    /// The file opened, when it is not the damaged one (one of `siblings`:
    /// the first part of a split image whose later part is damaged).
    open: Option<String>,
}

/// Sectors with content within `from..to`, at most about `cap` of them, spread
/// evenly.
fn used_sectors(bytes: &[u8], from: usize, to: usize, cap: usize) -> Ranges {
    let to = to.min(bytes.len());
    let all: Ranges = (from..to)
        .step_by(512)
        .filter(|&at| bytes[at..(at + 512).min(to)].iter().any(|&byte| byte != 0))
        .map(|at| (at, 512.min(to - at)))
        .collect();
    let step = all.len().div_ceil(cap).max(1);
    all.into_iter().step_by(step).collect()
}

fn target(name: &str, ranges: impl Fn(&[u8]) -> Ranges) -> Target {
    let bytes = fixtures::vdisk(name);
    let mut ranges = ranges(&bytes);
    ranges.extend(used_sectors(&bytes, 0, 1 << 20, 24));
    if let Some(end) = bytes.len().checked_sub(512) {
        ranges.push((end, 512));
    }
    ranges.retain(|&(start, len)| len > 0 && start < bytes.len());
    Target {
        name: name.to_owned(),
        bytes,
        ranges,
        siblings: Vec::new(),
        open: None,
    }
}

fn vhd_ranges(bytes: &[u8]) -> Ranges {
    let mut out = vec![(0, 512), (512, 1024)];
    if let (Some(table), Some(entries)) = (be(bytes, 512 + 16, 8), be(bytes, 512 + 28, 4))
        && let Ok(table) = usize::try_from(table)
    {
        out.push((table, (entries as usize).saturating_mul(4).min(1024)));
    }
    out
}

fn vdi_ranges(bytes: &[u8]) -> Ranges {
    let mut out = vec![(0, 512)];
    if let (Some(map), Some(entries)) = (le(bytes, 0x154, 4), le(bytes, 0x180, 4)) {
        out.push((map as usize, (entries as usize).saturating_mul(4).min(1024)));
    }
    out
}

fn vhdx_ranges(bytes: &[u8]) -> Ranges {
    let mut out = vec![
        (0, 520),
        (65536, 128),
        (131_072, 128),
        (196_608, 512),
        (262_144, 512),
    ];
    let count = le(bytes, 196_608 + 8, 4).unwrap_or(0).min(64) as usize;
    for index in 0..count {
        let entry = 196_608 + 16 + 32 * index;
        let (Some(at), Some(len)) = (le(bytes, entry + 16, 8), le(bytes, entry + 24, 4)) else {
            continue;
        };
        let at = at as usize;
        out.push((at, (len as usize).min(512)));
        // The metadata table and the items it points to.
        if bytes.get(at..at + 8) == Some(b"metadata") {
            let items = le(bytes, at + 10, 2).unwrap_or(0).min(64) as usize;
            for item in 0..items {
                let slot = at + 32 + 32 * item;
                if let (Some(offset), Some(length)) =
                    (le(bytes, slot + 16, 4), le(bytes, slot + 20, 4))
                {
                    out.push((at + offset as usize, (length as usize).min(64)));
                }
            }
        }
    }
    out
}

fn vmdk_ranges(bytes: &[u8]) -> Ranges {
    if bytes.starts_with(b"KDMV") {
        let mut out = vec![(0, 512)];
        let sector = |at| le(bytes, at, 8).map(|value| (value as usize).saturating_mul(512));
        if let (Some(descriptor), Some(size)) = (sector(28), sector(36)) {
            out.push((descriptor, size.min(1024)));
        }
        for at in [48, 56] {
            if let Some(directory) = sector(at).filter(|&directory| directory < bytes.len()) {
                out.push((directory, 512));
                if let Some(table) = le(bytes, directory, 4) {
                    out.push(((table as usize).saturating_mul(512), 512));
                }
            }
        }
        out.push((bytes.len().saturating_sub(1536), 1024));
        out
    } else {
        // A descriptor file.
        vec![(0, bytes.len().min(1024))]
    }
}

fn qcow2_ranges(bytes: &[u8]) -> Ranges {
    let mut out = vec![(0, 128), (0, 256)];
    let at = |value: Option<u64>| value.map(|value| value as usize);
    if let (Some(l1), Some(entries)) = (at(be(bytes, 40, 8)), at(be(bytes, 36, 4))) {
        out.push((l1, entries.saturating_mul(8).min(512)));
        for index in 0..entries.min(4) {
            if let Some(entry) = be(bytes, l1 + index * 8, 8) {
                out.push(((entry & 0x00ff_ffff_ffff_fe00) as usize, 512));
            }
        }
    }
    if let Some(table) = at(be(bytes, 48, 8)) {
        out.push((table, 256));
        if let Some(block) = be(bytes, table, 8) {
            out.push((block as usize, 256));
        }
    }
    if let (Some(snapshots), Some(count)) = (at(be(bytes, 64, 8)), be(bytes, 60, 4))
        && count > 0
    {
        out.push((snapshots, 256));
    }
    out
}

/// The places of a QCOW2 image's internal snapshots: the snapshot table
/// (every entry's fixed part, its extra data and names) and each snapshot's
/// L1 table and the start of its first L2 table, with the header fields that
/// lead to them.
fn qcow2_snapshot_ranges(bytes: &[u8]) -> Ranges {
    let mut out = vec![(56, 16)];
    let at = |value: Option<u64>| value.map(|value| value as usize);
    let (Some(mut entry), Some(count)) = (at(be(bytes, 64, 8)), be(bytes, 60, 4)) else {
        return out;
    };
    for _ in 0..count.min(16) {
        let fields = (
            at(be(bytes, entry, 8)),
            be(bytes, entry + 12, 2),
            be(bytes, entry + 14, 2),
            be(bytes, entry + 36, 4),
        );
        let (Some(l1), Some(id), Some(name), Some(extra)) = fields else {
            break;
        };
        out.push((entry, 40));
        let rest = (extra + id + name) as usize;
        out.push((entry + 40, rest.max(8)));
        out.push((l1, 64));
        if let Some(l2) = be(bytes, l1, 8) {
            out.push(((l2 & 0x00ff_ffff_ffff_fe00) as usize, 512));
        }
        entry = (entry + 40 + rest).next_multiple_of(8);
    }
    out
}

/// The places of a raw disk where partition tables lie.
fn partition_ranges(bytes: &[u8]) -> Ranges {
    let mut out = vec![(0, 512), (446, 64), (512, 512), (1024, 2048)];
    let len = bytes.len();
    out.push((len.saturating_sub(33 * 512), 2048));
    out.push((len.saturating_sub(512), 512));
    // Extended boot records.
    let mut next = (0..4).find_map(|index| {
        let entry = 446 + 16 * index;
        let kind = *bytes.get(entry + 4)?;
        matches!(kind, 5 | 0xF | 0x85)
            .then(|| le(bytes, entry + 8, 4).map(|start| start as usize))?
    });
    let extended = next;
    let mut hops = 0;
    while let (Some(start), Some(base)) = (next, extended) {
        if hops == 8 {
            break;
        }
        hops += 1;
        let ebr = start * 512;
        out.push((ebr, 512));
        next = le(bytes, ebr + 446 + 16 + 8, 4)
            .filter(|&link| link != 0)
            .map(|link| base + link as usize);
    }
    // The first sector of every partition.
    for index in 0..4 {
        if let Some(start) = le(bytes, 446 + 16 * index + 8, 4) {
            out.push((start as usize * 512, 512));
        }
    }
    out
}

/// The boot sector and the first records of the master file table of the NTFS
/// volume that starts at `volume`.
fn ntfs_ranges(bytes: &[u8], volume: usize) -> Ranges {
    let mut out = vec![(volume, 512), (volume, 96)];
    let cluster =
        le(bytes, volume + 0x0B, 2).unwrap_or(0) * le(bytes, volume + 0x0D, 1).unwrap_or(0);
    if let Some(lcn) = le(bytes, volume + 0x30, 8) {
        let mft = volume.saturating_add((lcn as usize).saturating_mul(cluster as usize));
        for record in 0..64 {
            out.push((mft + record * 1024, 512));
            out.push((mft + record * 1024 + 512, 512));
            // The attribute headers lie at the start: weigh them double.
            out.push((mft + record * 1024, 128));
        }
    }
    out.extend(used_sectors(bytes, volume, volume + (2 << 20), 128));
    out
}

fn vhd_targets() -> Vec<Target> {
    [
        "mbr-fat.vhd",
        "fat16-fixed.vhd",
        "qcow2-mbr.vhd",
        "exfat-gpt.vhd",
    ]
    .map(|name| target(name, vhd_ranges))
    .into()
}

fn vdi_targets() -> Vec<Target> {
    let mut out: Vec<Target> = ["qcow2-mbr.vdi", "qcow2-mbr-fixed.vdi", "exfat-gpt.vdi"]
        .map(|name| target(name, vdi_ranges))
        .into();
    // A snapshot and an undo image of `qcow2-mbr.vdi` (built: no tool in the
    // container writes them), with their parent and the machine file that
    // registers them beside them.
    let base = fixtures::vdisk("qcow2-mbr.vdi");
    let mut cursor = std::io::Cursor::new(&base);
    let disk = vdisk::open_disk(&mut cursor, base.len() as u64, vdisk::ContainerKind::VDI).unwrap();
    let mut current = Vec::new();
    disk.reader(std::io::Cursor::new(&base))
        .read_to_end(&mut current)
        .unwrap();
    for (image_type, uuid) in [
        (vdisk_builder::VDI_DIFFERENCING, [0x51; 16]),
        (vdisk_builder::VDI_UNDO, [0x52; 16]),
    ] {
        let child = vdisk_builder::vdi_child(
            &current,
            64 << 10,
            image_type,
            &base,
            uuid,
            &[
                ((1 << 20) + 512, vec![0xAB; 1024]),
                (3 << 20, vec![0xCD; 512]),
            ],
            &[40],
        );
        let name = format!("{{{}}}.vdi", vdisk_builder::uuid_text(&uuid));
        let media = [
            vdisk_builder::VboxMedium {
                uuid: vdisk_builder::vdi_uuid(&base, vdisk_builder::VDI_UUID_CREATE),
                location: "base.vdi".to_owned(),
                ..vdisk_builder::VboxMedium::default()
            },
            vdisk_builder::VboxMedium {
                uuid,
                location: name.clone(),
                parent: Some(0),
                ..vdisk_builder::VboxMedium::default()
            },
        ];
        let mut ranges = vdi_ranges(&child.bytes);
        ranges.extend(used_sectors(&child.bytes, 0, child.bytes.len(), 24));
        out.push(Target {
            name,
            bytes: child.bytes,
            ranges,
            siblings: vec![
                ("base.vdi".to_owned(), base.clone()),
                (
                    "VM.vbox".to_owned(),
                    vdisk_builder::vbox_file(&media).into_bytes(),
                ),
            ],
            open: None,
        });
    }
    out
}

fn vhdx_targets() -> Vec<Target> {
    [
        "gpt-fat-dynamic.vhdx",
        "gpt-fat-fixed.vhdx",
        "qcow2-mbr.vhdx",
        "exfat-gpt.vhdx",
    ]
    .map(|name| target(name, vhdx_ranges))
    .into()
}

fn vmdk_targets() -> Vec<Target> {
    let mut out: Vec<Target> = [
        "gpt-fat-sparse.vmdk",
        "gpt-fat-stream.vmdk",
        "qcow2-mbr.vmdk",
        "exfat-gpt.vmdk",
        "gpt-fat-2gbsparse-s001.vmdk",
    ]
    .map(|name| target(name, vmdk_ranges))
    .into();
    // Descriptors of split and flat images, with their extents beside them.
    let mut flat = target("gpt-fat-flat.vmdk", vmdk_ranges);
    flat.siblings.push((
        "gpt-fat-flat-flat.vmdk".into(),
        fixtures::vdisk("gpt-fat.img"),
    ));
    let mut sparse = target("gpt-fat-2gbsparse.vmdk", vmdk_ranges);
    sparse.siblings.push((
        "gpt-fat-2gbsparse-s001.vmdk".into(),
        fixtures::vdisk("gpt-fat-2gbsparse-s001.vmdk"),
    ));
    out.extend([flat, sparse]);
    out
}

/// The `ESXi` snapshot chain (`esx-base-000002.vmdk`, seSparse, over
/// `esx-base-000001.vmdk`, vmfsSparse, over a flat base): each snapshot
/// extent damaged with the newest snapshot's descriptor opened, and the
/// vmfsSparse snapshot opened by itself.
fn esx_targets() -> Vec<Target> {
    let files: Vec<(String, Vec<u8>)> = [
        "esx-base.vmdk",
        "esx-base-000001.vmdk",
        "esx-base-000001-delta.vmdk",
        "esx-base-000002.vmdk",
        "esx-base-000002-sesparse.vmdk",
    ]
    .iter()
    .map(|name| ((*name).to_owned(), fixtures::vdisk(name)))
    .chain([(
        "esx-base-flat.vmdk".to_owned(),
        fixtures::vdisk("gpt-fat.img"),
    )])
    .collect();
    let damaged = |name: &str, ranges: Ranges, open: &str| {
        let mut target = target(name, |_| ranges.clone());
        target.siblings = files
            .iter()
            .filter(|(other, _)| other != name)
            .cloned()
            .collect();
        target.open = (open != name).then(|| open.to_owned());
        target
    };
    // The vmfsSparse header, grain directory (sector 4) and first grain
    // table; the seSparse headers, grain directory (sector 4096) and first
    // grain table after it.
    let cowd = vec![(0, 64), (2048, 64), (2048 + 512, 512)];
    let sesparse = vec![(0, 512), (512, 64), (4096 * 512, 64), (4097 * 512, 512)];
    vec![
        damaged(
            "esx-base-000001-delta.vmdk",
            cowd.clone(),
            "esx-base-000002.vmdk",
        ),
        damaged("esx-base-000001-delta.vmdk", cowd, "esx-base-000001.vmdk"),
        damaged(
            "esx-base-000002-sesparse.vmdk",
            sesparse,
            "esx-base-000002.vmdk",
        ),
        damaged(
            "esx-base-000002.vmdk",
            vec![(0, 300)],
            "esx-base-000002.vmdk",
        ),
    ]
}

fn qcow2_targets() -> Vec<Target> {
    [
        "qcow2-v2.qcow2",
        "qcow2-v3.qcow2",
        "qcow2-512.qcow2",
        "qcow2-deflate.qcow2",
        "qcow2-zstd.qcow2",
        "qcow2-subclusters.qcow2",
        "qcow2-zero.qcow2",
        "qcow2-lazy.qcow2",
        "qcow2-refcount1.qcow2",
        "qcow2-refcount64.qcow2",
        "qcow2-snapshots.qcow2",
        "qcow2-gpt.qcow2",
    ]
    .map(|name| target(name, qcow2_ranges))
    .into()
}

/// QCOW2 images with the dirty bit (stale refcounts, one with internal
/// snapshots), whose refcounts the first change rebuilds by walking every L1
/// and L2 table (cycles, shared L2 tables, overflowing refcounts and tables
/// past the end of the file come from damaged entries).
fn qcow2_dirty_targets() -> Vec<Target> {
    ["qcow2-dirty.qcow2", "qcow2-dirty-snapshots.qcow2"]
        .map(|name| {
            let mut target = target(name, qcow2_ranges);
            target.ranges.extend(qcow2_snapshot_ranges(&target.bytes));
            target
        })
        .into()
}

/// Images with internal snapshots whose folders hold their own partitions
/// (`qcow2-internal-overlay.qcow2` reads through its backing file).
fn qcow2_snapshot_targets() -> Vec<Target> {
    let mut internal = target("qcow2-internal.qcow2", qcow2_snapshot_ranges);
    internal.ranges.extend(qcow2_ranges(&internal.bytes));
    let mut overlay = target("qcow2-internal-overlay.qcow2", qcow2_snapshot_ranges);
    overlay.siblings.push((
        "qcow2-internal-base.qcow2".into(),
        fixtures::vdisk("qcow2-internal-base.qcow2"),
    ));
    vec![internal, overlay]
}

fn partition_targets() -> Vec<Target> {
    [
        "gpt-fat.img",
        "qcow2-mbr.img",
        "ext-mbr.img",
        "ntfs-mbr.img",
        "exfat-gpt.img",
        "btrfs-mbr.img",
    ]
    .map(|name| target(name, partition_ranges))
    .into()
}

/// The ext2, ext3 and ext4 partitions of `ext-mbr.img` as bare volume images
/// (no partition table: found by their superblock), damaged in the
/// superblock, the group descriptors and the used sectors of their first
/// megabyte.
fn bare_ext_targets() -> Vec<Target> {
    let disk = fixtures::vdisk("ext-mbr.img");
    (0..3)
        .map(|index| {
            let entry = 446 + 16 * index;
            let start = le(&disk, entry + 8, 4).unwrap() as usize * 512;
            let len = le(&disk, entry + 12, 4).unwrap() as usize * 512;
            let bytes = disk[start..start + len].to_vec();
            let mut ranges = vec![(1024, 1024), (2048, 1024)];
            ranges.extend(used_sectors(&bytes, 0, 1 << 20, 24));
            Target {
                name: format!("ext-bare-{index}.img"),
                bytes,
                ranges,
                siblings: Vec::new(),
                open: None,
            }
        })
        .collect()
}

/// A device image of a Btrfs file system on several devices, damaged, with
/// the others undamaged beside it.
fn btrfs_device(name: &str, siblings: &[&str]) -> Target {
    let bytes = fixtures::vdisk(name);
    let ranges = used_sectors(&bytes, 0, bytes.len(), 48);
    Target {
        name: name.to_owned(),
        bytes,
        ranges,
        siblings: siblings
            .iter()
            .map(|&sibling| (sibling.to_owned(), fixtures::vdisk(sibling)))
            .collect(),
        open: None,
    }
}

fn btrfs_raid_targets() -> Vec<Target> {
    vec![
        btrfs_device("btrfs-raid1-1.img", &["btrfs-raid1-2.img"]),
        btrfs_device("btrfs-raid1-2.img", &["btrfs-raid1-1.img"]),
        btrfs_device("btrfs-raid0-1.img", &["btrfs-raid0-2.img"]),
        btrfs_device(
            "btrfs-raid10-1.img",
            &[
                "btrfs-raid10-2.img",
                "btrfs-raid10-3.img",
                "btrfs-raid10-4.img",
            ],
        ),
        btrfs_device("btrfs-raid1c3-2.img", &[]),
        // A damaged device found beside the one opened.
        Target {
            open: Some("btrfs-raid0-1.img".into()),
            ..btrfs_device("btrfs-raid0-2.img", &["btrfs-raid0-1.img"])
        },
        btrfs_device("btrfs-raid1-gpt.img", &[]),
    ]
}

/// Devices of RAID5 and RAID6 file systems, damaged: with every other
/// device, with one missing (rebuilds from P), with two missing (RAID6:
/// rebuilds from P and Q), and a damaged device found beside the one opened
/// (the damage reaches the rebuilds of other units through their rows).
fn btrfs_raid56_targets() -> Vec<Target> {
    vec![
        btrfs_device(
            "btrfs-raid5-1.img",
            &["btrfs-raid5-2.img", "btrfs-raid5-3.img"],
        ),
        btrfs_device("btrfs-raid5-2.img", &["btrfs-raid5-3.img"]),
        btrfs_device(
            "btrfs-raid6-1.img",
            &[
                "btrfs-raid6-2.img",
                "btrfs-raid6-3.img",
                "btrfs-raid6-4.img",
            ],
        ),
        btrfs_device("btrfs-raid6-3.img", &["btrfs-raid6-4.img"]),
        Target {
            open: Some("btrfs-raid5-1.img".into()),
            ..btrfs_device("btrfs-raid5-3.img", &["btrfs-raid5-1.img"])
        },
        Target {
            open: Some("btrfs-raid6-4.img".into()),
            ..btrfs_device("btrfs-raid6-2.img", &["btrfs-raid6-4.img"])
        },
    ]
}

fn ntfs_targets() -> Vec<Target> {
    let disk = target("ntfs-mbr.img", |bytes| ntfs_ranges(bytes, 1 << 20));
    // The partition alone, as `dd` dumps it: a bare volume.
    let bare_bytes = disk.bytes[1 << 20..3 << 20].to_vec();
    let bare = Target {
        name: "partition.img".into(),
        ranges: ntfs_ranges(&bare_bytes, 0),
        bytes: bare_bytes,
        siblings: Vec::new(),
        open: None,
    };
    // The metadata volume (named streams, reparse points of every kind).
    let meta = target("ntfs-meta.img", |bytes| ntfs_ranges(bytes, 0));
    // Files compressed by Windows (WOF: chunk tables, XPRESS and LZX chunks).
    let wof = target("ntfs-wof.img", |bytes| ntfs_ranges(bytes, 0));
    // Deduplicated files: the container headers, redirection tables, chunk
    // headers and stream maps of the chunk store are weighed most.
    let dedup_ranges = |bytes: &[u8]| {
        let mut out = ntfs_ranges(bytes, 0);
        // Reparse points lie 4 bytes off an 8-byte boundary.
        for magic in [&b"Cthr"[..], b"Rrtl", b"Ckhr", b"Smap", b"FeRp", b"DdRp"] {
            for at in occurrences(bytes, magic, 4) {
                out.push((at, 0x60));
                out.push((at, 0x60));
            }
        }
        out
    };
    let dedup = target("ntfs-dedup.img", dedup_ranges);
    // The same, as Windows Server 2025 wrote them.
    let dedup_win = target("ntfs-dedup-win.img", dedup_ranges);
    vec![disk, bare, meta, wof, dedup, dedup_win]
}

/// Dirty NTFS volumes whose log is replayed (`ntfs-log.img`, version 1.1,
/// and `ntfs-log2.img`, version 2.0): their restart pages and log record
/// pages are weighed most, besides the master file table.
fn ntfs_log_targets() -> Vec<Target> {
    let ranges = |bytes: &[u8]| {
        let mut out = ntfs_ranges(bytes, 0);
        if let Some(log) = occurrences(bytes, b"RSTR", 512).first().copied() {
            // The restart areas, the client records and the tail pages.
            for page in 0..4 {
                out.push((log + page * 4096, 512));
                out.push((log + page * 4096, 128));
            }
            out.extend(used_sectors(bytes, log, log + (256 << 10), 160));
        }
        out
    };
    vec![
        target("ntfs-log.img", ranges),
        target("ntfs-log2.img", ranges),
    ]
}

/// The split raw image `gpt-fat-split.img.001` to `.004` (GNU split of
/// `gpt-fat.img`), each part damaged (and cut: parts of the wrong size) with
/// the first part opened, and the second part opened by itself.
fn split_targets() -> Vec<Target> {
    let names: Vec<String> = (1..=4)
        .map(|number| format!("gpt-fat-split.img.{number:03}"))
        .collect();
    let parts: Vec<Vec<u8>> = names.iter().map(|name| fixtures::vdisk(name)).collect();
    let damaged = |index: usize, open: &str| {
        let ranges = if index == 0 {
            partition_ranges(&parts[0])
        } else {
            // The FAT boot sector and tables (part 2), the backup GPT (part 4).
            vec![(0, 512), (512, 4096)]
        };
        let mut target = Target {
            name: names[index].clone(),
            bytes: parts[index].clone(),
            ranges,
            siblings: names
                .iter()
                .zip(&parts)
                .enumerate()
                .filter(|(other, _)| *other != index)
                .map(|(_, (name, bytes))| (name.clone(), bytes.clone()))
                .collect(),
            open: (open != names[index]).then(|| open.to_owned()),
        };
        target
            .ranges
            .extend(used_sectors(&target.bytes, 0, 1 << 20, 24));
        if let Some(end) = target.bytes.len().checked_sub(512) {
            target.ranges.push((end, 512));
        }
        target
    };
    vec![
        damaged(0, &names[0]),
        damaged(1, &names[0]),
        damaged(3, &names[0]),
        damaged(1, &names[1]),
    ]
}

/// Where `needle` starts in `bytes` at multiples of `align`.
fn occurrences(bytes: &[u8], needle: &[u8], align: usize) -> Vec<usize> {
    (0..bytes.len())
        .step_by(align)
        .filter(|&at| bytes.get(at..at + needle.len()) == Some(needle))
        .collect()
}

/// The places of LVM2 physical volumes: labels, metadata area headers and
/// text, dm-raid superblocks, mirror logs, thin pool metadata and snapshot
/// copy-on-write headers and exception areas.
fn lvm_ranges(bytes: &[u8]) -> Ranges {
    let mut out = Ranges::new();
    for label in occurrences(bytes, b"LABELONE", 512) {
        out.extend([(label, 512), (label + 0x14, 64)]);
    }
    for header in occurrences(bytes, b" LVM2 x[5A%r0N*>", 512) {
        // The header (magic at 4), then the text it points to.
        let header = header - 4;
        out.push((header, 512));
        // The first raw location: offset (from the header) and size.
        if let (Some(offset), Some(size)) = (le(bytes, header + 40, 8), le(bytes, header + 48, 8)) {
            out.push((
                header.saturating_add(offset as usize),
                (size as usize).min(4096),
            ));
        }
    }
    // dm-raid superblocks ("DmRd" little-endian) and mirror logs ("MiRr").
    for superblock in occurrences(bytes, &0x6452_6D44_u32.to_le_bytes(), 512) {
        out.extend([(superblock, 120), (superblock, 32)]);
    }
    for log in occurrences(bytes, &0x4D69_5272_u32.to_le_bytes(), 512) {
        out.push((log, 1536));
    }
    // Thin pool superblocks (magic at 32) and the metadata blocks after them.
    for superblock in occurrences(bytes, &27_022_010_u64.to_le_bytes(), 4096) {
        let superblock = superblock - 32;
        out.extend([(superblock, 512), (superblock + 320, 48)]);
        out.extend(used_sectors(
            bytes,
            superblock + 4096,
            superblock + (64 << 10),
            32,
        ));
    }
    // Snapshot stores: the header and the first exception area.
    for header in occurrences(bytes, &0x7041_6E53_u32.to_le_bytes(), 512) {
        out.push((header, 16));
        if let Some(chunk) = le(bytes, header + 12, 4) {
            out.push((header + (chunk as usize).saturating_mul(512), 512));
        }
    }
    out
}

/// The bare LUKS volumes: their headers (the LUKS1 header, the binary
/// LUKS2 headers and their JSON) and the encrypted sectors of their FAT
/// volume.
fn luks_targets() -> Vec<Target> {
    [
        "luks1.img",
        "luks2-pbkdf2.img",
        "luks2-argon2id.img",
        "luks2-reencrypted.img",
    ]
    .map(|name| {
        target(name, |bytes| {
            // LUKS1: the payload offset in sectors; LUKS2: the offset of the
            // segment in the JSON (512 KiB or 1 MiB in the fixtures).
            let payload = match be(bytes, 6, 2) {
                Some(1) => be(bytes, 104, 4).map_or(0, |sectors| sectors as usize * 512),
                _ => luks2_payload(bytes).unwrap_or(512 << 10),
            };
            let mut out = vec![(0, 592), (0, 4096), (4096, 12_288), (16_384, 4096)];
            out.extend(used_sectors(bytes, payload, payload + (128 << 10), 32));
            out
        })
    })
    .into()
}

/// The offset of the (only) segment in the JSON of the primary LUKS2 header
/// of `bytes`.
fn luks2_payload(bytes: &[u8]) -> Option<usize> {
    let json = bytes.get(4096..16_384)?;
    let json = std::str::from_utf8(&json[..json.iter().position(|byte| *byte == 0)?]).ok()?;
    let segments = &json[json.find("\"segments\"")?..];
    let offset = &segments[segments.find("\"offset\":\"")? + 10..];
    offset[..offset.find('"')?].parse().ok()
}

/// The bare `BitLocker` volumes whose conversion is complete: the volume
/// header, the three FVE metadata blocks, and the encrypted sectors of their
/// FAT volume and of its moved first sectors.
fn bitlocker_targets() -> Vec<Target> {
    [
        "bitlocker-xts128.img",
        "bitlocker-elephant256.img",
        "bitlocker-cbc128-togo.img",
    ]
    .map(|name| {
        target(name, |bytes| {
            let mut out = vec![(0, 512)];
            for block in occurrences(bytes, b"-FVE-FS-", 512) {
                if block > 0 {
                    out.push((block, 1024));
                }
            }
            // The FAT volume (40 KiB) and its first 16 sectors after it.
            out.extend(used_sectors(bytes, 8192, 49_152, 32));
            out
        })
    })
    .into()
}

fn lvm_targets() -> Vec<Target> {
    let mut out: Vec<Target> = ["lvm-raid.img", "lvm-thin.img", "lvm-gpt.img"]
        .map(|name| target(name, lvm_ranges))
        .into();
    // The PVs of `lvm-raid.img` (its partitions) as images of their own: one
    // damaged, the others beside it.
    let raid = fixtures::vdisk("lvm-raid.img");
    let pv = |number: usize| {
        let start = (1 << 20) + number * 1_605_632;
        raid[start..start + 1_605_632].to_vec()
    };
    for damaged in [1, 3] {
        let bytes = pv(damaged);
        let mut ranges = lvm_ranges(&bytes);
        ranges.extend(used_sectors(&bytes, 0, bytes.len(), 24));
        out.push(Target {
            name: format!("pv{damaged}.img"),
            ranges,
            bytes,
            siblings: (0..4)
                .filter(|number| *number != damaged)
                .map(|number| (format!("pv{number}.img"), pv(number)))
                .collect(),
            open: None,
        });
    }
    out
}

/// The places of the `SquashFS` image at `start` of `bytes`: its superblock,
/// the start of each table (and, for tables found through a list of blocks,
/// that list), blocks in the middle of the inode and folder tables, and the
/// first data blocks.
fn squashfs_ranges(bytes: &[u8], start: usize) -> Ranges {
    let field = |at: usize| le(bytes, start + at, 8).and_then(|at| usize::try_from(at).ok());
    // The superblock counts twice.
    let mut out = vec![(start, 96), (start, 96), (start + 96, 512)];
    for at in [48, 56, 64, 72, 80] {
        if let Some(table) = field(at).and_then(|table| table.checked_add(start)) {
            out.push((table, 512));
            out.push((table.saturating_sub(256), 256));
        }
    }
    if let (Some(inodes), Some(folders)) = (field(64), field(72)) {
        let middle = usize::midpoint(inodes, folders);
        out.push((start + middle, 1024));
        out.push((start + folders + 1024, 1024));
    }
    out
}

/// `SquashFS` images of every compressor, one without compression (its inodes
/// and folders are hit directly: it counts four times), the one in an
/// `AppImage` and one in a partition.
fn squashfs_targets() -> Vec<Target> {
    let mut out: Vec<Target> = [
        "gzip", "xz", "lzma", "zstd", "lzo", "lz4", "plain", "plain", "plain", "plain",
    ]
    .map(|name| {
        target(&format!("squashfs-{name}.squashfs"), |bytes| {
            squashfs_ranges(bytes, 0)
        })
    })
    .into();
    out.push(target("squashfs-tool.AppImage", |bytes| {
        let start = bytes.windows(4).position(|magic| magic == b"hsqs");
        let mut ranges = squashfs_ranges(bytes, start.unwrap());
        // The ELF header and its section table.
        ranges.push((0, 64));
        ranges.push((128, 256));
        ranges
    }));
    out.push(target("squashfs-mbr.img", |bytes| {
        squashfs_ranges(bytes, 1 << 20)
    }));
    out
}

// ---------------------------------------------------------------------------
// The damage.

#[derive(Clone, Debug)]
struct Edit {
    range: prop::sample::Index,
    at: prop::sample::Index,
    width: usize,
    value: u64,
    big_endian: bool,
}

#[derive(Clone, Debug)]
enum Cut {
    None,
    /// Anywhere.
    Anywhere(prop::sample::Index),
    /// Within the last bytes (footers, the end of tables).
    Tail(usize),
    /// Within the first bytes (headers).
    Head(usize),
}

fn edit() -> impl Strategy<Value = Edit> {
    let value = prop_oneof![
        3 => any::<u64>(),
        1 => Just(0),
        1 => Just(1),
        1 => Just(u64::MAX),
        1 => Just(0x7FFF_FFFF),
        1 => Just(0x8000_0000),
        1 => Just(0xFFFF_FFFF),
        1 => Just(0x8000_0000_0000_0000),
        1 => 0_u64..65536,
    ];
    (
        any::<prop::sample::Index>(),
        any::<prop::sample::Index>(),
        prop::sample::select(vec![1_usize, 1, 2, 4, 4, 8]),
        value,
        any::<bool>(),
    )
        .prop_map(|(range, at, width, value, big_endian)| Edit {
            range,
            at,
            width,
            value,
            big_endian,
        })
}

fn edits() -> impl Strategy<Value = Vec<Edit>> {
    prop::collection::vec(edit(), 1..6)
}

fn cut() -> impl Strategy<Value = Cut> {
    prop_oneof![
        4 => Just(Cut::None),
        1 => any::<prop::sample::Index>().prop_map(Cut::Anywhere),
        1 => (1_usize..8192).prop_map(Cut::Tail),
        1 => (0_usize..65536).prop_map(Cut::Head),
    ]
}

fn damage(target: &Target, edits: &[Edit], cut: &Cut) -> Vec<u8> {
    let mut bytes = target.bytes.clone();
    for edit in edits {
        let (start, len) = target.ranges[edit.range.index(target.ranges.len())];
        let at = start + edit.at.index(len);
        let value = if edit.big_endian {
            edit.value.to_be_bytes()[8 - edit.width..].to_vec()
        } else {
            edit.value.to_le_bytes()[..edit.width].to_vec()
        };
        for (offset, byte) in value.into_iter().enumerate() {
            if let Some(slot) = bytes.get_mut(at + offset) {
                *slot = byte;
            }
        }
    }
    match cut {
        Cut::None => {}
        Cut::Anywhere(index) => bytes.truncate(index.index(bytes.len())),
        Cut::Tail(count) => bytes.truncate(bytes.len().saturating_sub(*count)),
        Cut::Head(count) => bytes.truncate(*count),
    }
    bytes
}

/// Damages `targets[index]` and runs the checks on it.
fn check(serial: &Serial, targets: &[Target], index: usize, edits: &[Edit], cut: &Cut) -> Seen {
    let mut seen = Seen::default();
    with_damaged(serial, targets, index, edits, cut, &mut |path| {
        seen = bounded(|| exercise(path));
    });
    seen
}

/// Damages `targets[index]` and runs the checks and a change on it: whether
/// the change worked.
fn check_write(
    serial: &Serial,
    targets: &[Target],
    index: usize,
    edits: &[Edit],
    cut: &Cut,
) -> bool {
    let mut written = false;
    with_damaged(serial, targets, index, edits, cut, &mut |path| {
        written = bounded(|| exercise_write(path));
    });
    written
}

/// Damages the `BitLocker` volume `targets[index]`, then unlocks and changes
/// it: whether the change worked.
fn check_bitlocker_write(
    serial: &Serial,
    targets: &[Target],
    index: usize,
    edits: &[Edit],
    cut: &Cut,
) -> bool {
    let mut written = false;
    with_damaged(serial, targets, index, edits, cut, &mut |path| {
        written = bounded(|| exercise_encrypted_write(path, 2_000));
    });
    written
}

/// Damages the LUKS volume `targets[index]`, then unlocks and changes it:
/// whether the change worked.
fn check_luks_write(
    serial: &Serial,
    targets: &[Target],
    index: usize,
    edits: &[Edit],
    cut: &Cut,
) -> bool {
    let mut written = false;
    with_damaged(serial, targets, index, edits, cut, &mut |path| {
        written = bounded(|| exercise_luks_write(path));
    });
    written
}

/// Writes `targets[index]` damaged into a temporary folder (with its
/// siblings) and runs `run` on the file to open.
fn with_damaged(
    _serial: &Serial,
    targets: &[Target],
    index: usize,
    edits: &[Edit],
    cut: &Cut,
    run: &mut dyn FnMut(&Path),
) {
    let target = &targets[index % targets.len()];
    let bytes = damage(target, edits, cut);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(&target.name);
    write_sparse(&path, &bytes);
    for (name, data) in &target.siblings {
        write_sparse(&dir.path().join(name), data);
    }
    drop(bytes);
    let path = target
        .open
        .as_ref()
        .map_or(path, |name| dir.path().join(name));
    run(&path);
}

/// Writes `bytes` to `path`, skipping blocks of zeros (most of a device
/// image), which keeps the many cases of big images cheap.
fn write_sparse(path: &std::path::Path, bytes: &[u8]) {
    use std::io::{Seek, SeekFrom, Write};
    let mut file = std::fs::File::create(path).unwrap();
    for (index, block) in bytes.chunks(4096).enumerate() {
        if block.iter().any(|&byte| byte != 0) {
            file.seek(SeekFrom::Start(index as u64 * 4096)).unwrap();
            file.write_all(block).unwrap();
        }
    }
    file.set_len(bytes.len() as u64).unwrap();
}

fn cases() -> ProptestConfig {
    ProptestConfig::with_cases(
        std::env::var("LCMD_CORRUPTION_CASES")
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(400),
    )
}

macro_rules! corruption_test {
    ($name:ident, $targets:ident) => {
        proptest! {
            #![proptest_config(cases())]

            #[test]
            fn $name(index in 0_usize..64, edits in edits(), cut in cut()) {
                static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
                let serial = serial();
                let _ = check(&serial, TARGETS.get_or_init($targets), index, &edits, &cut);
            }
        }
    };
}

corruption_test!(damaged_vhd_images_are_contained, vhd_targets);
corruption_test!(damaged_vdi_images_are_contained, vdi_targets);
corruption_test!(damaged_vhdx_images_are_contained, vhdx_targets);
corruption_test!(damaged_vmdk_images_are_contained, vmdk_targets);
corruption_test!(damaged_esx_snapshots_are_contained, esx_targets);
corruption_test!(damaged_qcow2_images_are_contained, qcow2_targets);
corruption_test!(
    damaged_qcow2_snapshots_are_contained,
    qcow2_snapshot_targets
);
corruption_test!(damaged_partition_tables_are_contained, partition_targets);
corruption_test!(damaged_bare_ext_volumes_are_contained, bare_ext_targets);

proptest! {
    #![proptest_config(cases())]

    /// Damaged dirty QCOW2 images: the refcount rebuild of the first change
    /// is contained too.
    #[test]
    fn damaged_dirty_qcow2_images_are_contained_when_written(
        index in 0_usize..64,
        edits in edits(),
        cut in cut(),
    ) {
        static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
        let serial = serial();
        let _ = check_write(&serial, TARGETS.get_or_init(qcow2_dirty_targets), index, &edits, &cut);
    }
}
proptest! {
    #![proptest_config(cases())]

    /// Damaged VMDK images, written: the writers of streamOptimized images
    /// and of descriptors with flat and sparse extent files parse the image
    /// again (footer, grain tables, extents) and are contained too.
    #[test]
    fn damaged_vmdk_images_are_contained_when_written(
        index in 0_usize..64,
        edits in edits(),
        cut in cut(),
    ) {
        static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
        let serial = serial();
        let _ = check_write(&serial, TARGETS.get_or_init(vmdk_targets), index, &edits, &cut);
    }
}
proptest! {
    #![proptest_config(cases())]

    /// Damaged LUKS volumes, unlocked and written: the encrypting writer is
    /// contained too.
    #[test]
    fn damaged_luks_volumes_are_contained_when_written(
        index in 0_usize..64,
        edits in edits(),
        cut in cut(),
    ) {
        static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
        let serial = serial();
        let _ = check_luks_write(&serial, TARGETS.get_or_init(luks_targets), index, &edits, &cut);
    }
}
proptest! {
    // A sixteenth of the cases: each unlocks with the password (a million
    // SHA-256 rounds, about two seconds in a debug build).
    #![proptest_config(ProptestConfig::with_cases(cases().cases.div_ceil(16)))]

    /// Damaged `BitLocker` volumes, unlocked and written: the encrypting
    /// writer and its placement of sectors are contained too.
    #[test]
    fn damaged_bitlocker_volumes_are_contained_when_written(
        index in 0_usize..64,
        edits in edits(),
        cut in cut(),
    ) {
        static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
        let serial = serial();
        let _ = check_bitlocker_write(
            &serial,
            TARGETS.get_or_init(bitlocker_targets),
            index,
            &edits,
            &cut,
        );
    }
}
corruption_test!(damaged_ntfs_volumes_are_contained, ntfs_targets);
corruption_test!(damaged_ntfs_logs_are_contained, ntfs_log_targets);
corruption_test!(damaged_split_raw_images_are_contained, split_targets);
corruption_test!(damaged_btrfs_devices_are_contained, btrfs_raid_targets);
corruption_test!(
    damaged_btrfs_parity_devices_are_contained,
    btrfs_raid56_targets
);
corruption_test!(damaged_lvm_volumes_are_contained, lvm_targets);
corruption_test!(damaged_squashfs_images_are_contained, squashfs_targets);

// ---------------------------------------------------------------------------
// Btrfs extended attributes.

/// CRC-32C (Castagnoli), the checksum of the Btrfs tree blocks of the
/// fixtures.
fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0x82F6_3B78
            };
        }
    }
    !crc
}

/// The leaves of the bare Btrfs volume `bytes` that hold extended attribute
/// items (`XATTR_ITEM`, type 24): their offsets and node size.
fn btrfs_xattr_leaves(bytes: &[u8]) -> (Vec<usize>, usize) {
    let superblock = 0x1_0000;
    let nodesize = le(bytes, superblock + 0x94, 4).unwrap_or(4096) as usize;
    let fsid = &bytes[superblock + 0x20..superblock + 0x30];
    let mut leaves = Vec::new();
    for block in (0..bytes.len().saturating_sub(nodesize)).step_by(nodesize) {
        let node = &bytes[block..block + nodesize];
        if &node[0x20..0x30] != fsid || node[0x64] != 0 {
            continue;
        }
        let count = le(node, 0x60, 4).unwrap_or(0) as usize;
        if (0..count)
            .map(|index| 101 + index * 25)
            .take_while(|at| at + 25 <= nodesize)
            .any(|at| node[at + 8] == 24)
        {
            leaves.push(block);
        }
    }
    (leaves, nodesize)
}

/// The places of the extended attribute items in the leaves `leaves`: their
/// headers (key, offset and size) and their data.
fn btrfs_xattr_ranges(bytes: &[u8], leaves: &[usize], nodesize: usize) -> Ranges {
    let mut out = Ranges::new();
    for &block in leaves {
        let node = &bytes[block..block + nodesize];
        let count = le(node, 0x60, 4).unwrap_or(0) as usize;
        for at in (0..count).map(|index| 101 + index * 25) {
            if at + 25 > nodesize {
                break;
            }
            if node[at + 8] != 24 {
                continue;
            }
            let offset = le(node, at + 17, 4).unwrap_or(0) as usize;
            let size = le(node, at + 21, 4).unwrap_or(0) as usize;
            out.push((block + at, 25));
            if 101 + offset + size <= nodesize && size > 0 {
                out.push((block + 101 + offset, size));
            }
        }
    }
    out
}

/// `btrfs-bare.img` with its extended attribute items as the places to
/// damage, and the leaves that hold them (resigned after each change, so
/// that the attribute parser sees the damage instead of the checksum check).
fn btrfs_xattr_target() -> (Target, Vec<usize>, usize) {
    let bytes = fixtures::vdisk("btrfs-bare.img");
    let (leaves, nodesize) = btrfs_xattr_leaves(&bytes);
    assert!(
        !leaves.is_empty(),
        "btrfs-bare.img has no extended attributes"
    );
    let ranges = btrfs_xattr_ranges(&bytes, &leaves, nodesize);
    let target = Target {
        name: "btrfs.img".into(),
        bytes,
        ranges,
        siblings: Vec::new(),
        open: None,
    };
    (target, leaves, nodesize)
}

/// Damages the extended attribute items of `btrfs-bare.img` (`edits`),
/// resigns their leaves and runs the checks; the properties read every
/// file's attributes.
fn check_btrfs_xattrs(_serial: &Serial, edits: &[Edit]) -> Seen {
    static TARGET: OnceLock<(Target, Vec<usize>, usize)> = OnceLock::new();
    let (target, leaves, nodesize) = TARGET.get_or_init(btrfs_xattr_target);
    let mut bytes = damage(target, edits, &Cut::None);
    for &leaf in leaves {
        let sum = crc32c(&bytes[leaf + 0x20..leaf + nodesize]);
        bytes[leaf..leaf + 4].copy_from_slice(&sum.to_le_bytes());
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(&target.name);
    write_sparse(&path, &bytes);
    drop(bytes);
    bounded(|| exercise(&path))
}

proptest! {
    #![proptest_config(cases())]

    /// Damaged extended attribute items of a Btrfs volume (lengths, names,
    /// types, hashes; their leaves resigned) are contained.
    #[test]
    fn damaged_btrfs_xattr_items_are_contained(edits in edits()) {
        let serial = serial();
        let _ = check_btrfs_xattrs(&serial, &edits);
    }
}

#[test]
fn undamaged_btrfs_xattr_items_pass_the_checks() {
    let serial = serial();
    let seen = check_btrfs_xattrs(&serial, &[]);
    assert!(seen.disk);
    assert!(seen.files > 5, "{} files", seen.files);
    // The attributes read (checksums of the resigned leaves still match).
    let (target, _, _) = btrfs_xattr_target();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(&target.name);
    write_sparse(&path, &target.bytes);
    let extended = ArchiveVfs::default()
        .extended(
            &Location::Archive {
                container: Box::new(Location::local(&path)),
                inner: ArchivePath("readme.txt".into()),
            },
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(extended.xattrs().len(), 2);
}

#[test]
fn undamaged_fixtures_pass_the_checks() {
    let serial = serial();
    for targets in [
        vhd_targets(),
        vdi_targets(),
        vhdx_targets(),
        vmdk_targets(),
        esx_targets(),
        qcow2_targets(),
        qcow2_snapshot_targets(),
        qcow2_dirty_targets(),
        partition_targets(),
        ntfs_targets(),
        split_targets(),
        btrfs_raid_targets(),
        btrfs_raid56_targets(),
        lvm_targets(),
    ] {
        for index in 0..targets.len() {
            let seen = check(&serial, &targets, index, &[], &Cut::None);
            // A later part of a split image opened by itself is no disk.
            if targets[index].name == "gpt-fat-split.img.002" && targets[index].open.is_none() {
                assert!(!seen.disk, "{} opens by itself", targets[index].name);
                continue;
            }
            assert!(seen.disk, "{} does not open", targets[index].name);
            // Descriptors and extents alone (and bare partitions of other
            // kinds) hold no files.
            println!("{}: {} files", targets[index].name, seen.files);
        }
    }
    // Undamaged dirty images and the VMDK subformats take the change.
    let targets = qcow2_dirty_targets();
    for index in 0..targets.len() {
        assert!(
            check_write(&serial, &targets, index, &[], &Cut::None),
            "{} cannot be changed",
            targets[index].name
        );
    }
    let targets = luks_targets();
    for (index, target) in targets.iter().enumerate() {
        assert!(
            check_luks_write(&serial, &targets, index, &[], &Cut::None),
            "{} cannot be changed",
            target.name
        );
    }
    let targets = bitlocker_targets();
    for (index, target) in targets.iter().enumerate() {
        assert!(
            check_bitlocker_write(&serial, &targets, index, &[], &Cut::None),
            "{} cannot be changed",
            target.name
        );
    }
    let targets = vmdk_targets();
    for (index, target) in targets.iter().enumerate() {
        if target.name != "exfat-gpt.vmdk" {
            assert!(
                check_write(&serial, &targets, index, &[], &Cut::None),
                "{} cannot be changed",
                target.name
            );
        }
    }
}

#[test]
fn undamaged_squashfs_fixtures_read_their_files() {
    let serial = serial();
    let targets = squashfs_targets();
    for (index, target) in targets.iter().enumerate() {
        let seen = check(&serial, &targets, index, &[], &Cut::None);
        assert!(seen.files > 100, "{}: {} files", target.name, seen.files);
    }
}

// ---------------------------------------------------------------------------
// XFS.

/// A piece of XFS metadata: where it lies, its bytes, and where in it its
/// checksum lies (version 5).
#[derive(Clone, Copy)]
struct XfsBlock {
    at: usize,
    len: usize,
    crc: Option<usize>,
}

/// The metadata of the XFS volume `bytes` that the reader reads: the
/// superblock, inodes, folder, extent, attribute and link blocks (found by
/// their magic numbers).
fn xfs_metadata(bytes: &[u8]) -> Vec<XfsBlock> {
    let field = |at, width| be(bytes, at, width).unwrap() as usize;
    let (block, sector, inode) = (field(4, 4), field(102, 2), field(104, 2));
    let folder = block << bytes[192];
    let v5 = field(100, 2) & 0xF == 5;
    let mut out = vec![XfsBlock {
        at: 0,
        len: sector,
        crc: v5.then_some(224),
    }];
    for at in (sector..bytes.len()).step_by(inode.min(512)) {
        let (len, crc) = match &bytes[at..at + 10] {
            [b'I', b'N', _, _, 1..=3, ..] => (inode, 100),
            [b'X', b'D', b'B' | b'D', b'3', ..] | [b'X', b'D', b'2', b'B' | b'D', ..] => {
                (folder, 4)
            }
            [b'B', b'M', b'A', b'3' | b'P', ..] => (block, 64),
            [b'X', b'S', b'L', b'M', ..]
            | [b'X', b'A', b'R', b'M', ..]
            | [.., 0x3E | 0xFE, 0xBE]
            | [.., 0x3B | 0xFB, 0xEE] => (block, 12),
            _ => continue,
        };
        if at + len <= bytes.len() {
            let crc = v5.then_some(crc);
            out.push(XfsBlock { at, len, crc });
        }
    }
    out
}

/// A bare XFS volume and its metadata. The start of every kind of metadata
/// is damaged more often than the rest, the superblock most.
fn xfs_target(name: &str, bytes: Vec<u8>) -> (Target, Vec<XfsBlock>) {
    let metadata = xfs_metadata(&bytes);
    let mut ranges: Ranges = vec![(0, 272); 8];
    let mut seen = std::collections::HashMap::<[u8; 2], usize>::new();
    for block in &metadata {
        // Inodes and folder blocks are many: about the first hundred of each
        // kind.
        let kind = [bytes[block.at], bytes[block.at + 1]];
        let count = seen.entry(kind).or_default();
        *count += 1;
        if *count <= 100 {
            ranges.push((block.at, block.len.min(256)));
            ranges.push((block.at, block.len));
        }
    }
    // The log.
    let field = |at, width| be(&bytes, at, width).unwrap() as usize;
    let number = field(48, 8);
    let group = number >> bytes[124];
    let log = (group * field(84, 4) + (number & ((1 << bytes[124]) - 1))) * field(4, 4);
    ranges.extend([(log, 512), (log, 4096)]);
    let target = Target {
        name: name.to_owned(),
        bytes,
        ranges,
        siblings: Vec::new(),
        open: None,
    };
    (target, metadata)
}

/// XFS volumes of version 4 and of every feature of version 5, small ones
/// (they count more often, being faster) and those with every form.
fn xfs_targets() -> Vec<(Target, Vec<XfsBlock>)> {
    let disk = fixtures::vdisk("xfs-mbr.img");
    let volume = |start: usize| disk[start << 20..(start + 16) << 20].to_vec();
    let mut out = Vec::new();
    for _ in 0..2 {
        out.push(xfs_target("v4.img", volume(1)));
        out.push(xfs_target("rhel8.img", volume(17)));
        out.push(xfs_target("dirty.img", fixtures::vdisk("xfs-dirty.img")));
    }
    for name in ["xfs-forms.img", "xfs-large.img", "xfs-v4.img"] {
        out.push(xfs_target(name, fixtures::vdisk(name)));
    }
    out
}

/// Damages an XFS volume and runs the checks on it; with `resign`, the
/// checksums of what was changed are made right again, so that the parsers
/// see the damage instead of the checksum check.
fn check_xfs(_serial: &Serial, index: usize, edits: &[Edit], cut: &Cut, resign: bool) -> Seen {
    static TARGETS: OnceLock<Vec<(Target, Vec<XfsBlock>)>> = OnceLock::new();
    let targets = TARGETS.get_or_init(xfs_targets);
    let (target, metadata) = &targets[index % targets.len()];
    let mut bytes = damage(target, edits, cut);
    if resign {
        for block in metadata {
            let Some(crc) = block.crc else { continue };
            let range = block.at..block.at + block.len;
            let Some(data) = bytes.get_mut(range.clone()) else {
                continue;
            };
            if *data != target.bytes[range] {
                data[crc..crc + 4].fill(0);
                let sum = crc32c(data);
                data[crc..crc + 4].copy_from_slice(&sum.to_le_bytes());
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(&target.name);
    write_sparse(&path, &bytes);
    drop(bytes);
    bounded(|| exercise(&path))
}

proptest! {
    #![proptest_config(cases())]

    /// Damaged metadata of XFS volumes whose checksums match.
    #[test]
    fn damaged_xfs_metadata_is_contained(
        index in 0_usize..64,
        edits in edits(),
        cut in cut(),
    ) {
        let serial = serial();
        let _ = check_xfs(&serial, index, &edits, &cut, true);
    }
}
proptest! {
    // A quarter of the cases: most end at a checksum.
    #![proptest_config(ProptestConfig::with_cases(cases().cases.div_ceil(4)))]

    #[test]
    fn damaged_xfs_volumes_are_contained(
        index in 0_usize..64,
        edits in edits(),
        cut in cut(),
    ) {
        let serial = serial();
        let _ = check_xfs(&serial, index, &edits, &cut, false);
    }
}

#[test]
fn undamaged_xfs_fixtures_read_their_files() {
    let serial = serial();
    for index in 0..9 {
        let seen = check_xfs(&serial, index, &[], &Cut::None, true);
        assert!(seen.files >= 9, "{index}: {} files", seen.files);
    }
}

// ---------------------------------------------------------------------------
// ext4 encrypted folders (fscrypt).

/// The passphrases of the encrypted folders of `ext-fscrypt.img`.
const FSCRYPT_PASSWORDS: [&str; 2] = ["correct horse", "login secret"];
/// Where its ext4 partition lies, and its block size.
const FSCRYPT_PARTITION: std::ops::Range<usize> = (1 << 20)..(3 << 20);
const FSCRYPT_BLOCK: usize = 1024;

/// Whether the block at `at` starts a file of the `fscrypt` tool's metadata
/// (a policy or protector record: field 1, a descriptor of 16 or 32 hex
/// digits).
fn fscrypt_record(bytes: &[u8], at: usize) -> bool {
    let len = match bytes.get(at..at + 2) {
        Some([0x0A, 0x10]) => 16,
        Some([0x0A, 0x20]) => 32,
        _ => return false,
    };
    bytes
        .get(at + 2..at + 2 + len)
        .is_some_and(|text| text.iter().all(u8::is_ascii_hexdigit))
}

/// `ext-fscrypt.img` with the used blocks of its partition as the places to
/// damage (inodes and their encryption contexts, folders and encrypted
/// names, encrypted contents), except the records of the `fscrypt` tool:
/// damaged costs there may legitimately ask Argon2id for gigabytes, as the
/// tool allows, which the allocation limit of these cases would refuse. The
/// records' parser has its own property test below.
fn fscrypt_targets() -> Vec<Target> {
    let bytes = fixtures::vdisk("ext-fscrypt.img");
    let records: Vec<usize> = FSCRYPT_PARTITION
        .step_by(FSCRYPT_BLOCK)
        .filter(|&at| fscrypt_record(&bytes, at))
        .collect();
    assert!(records.len() >= 4, "{} fscrypt records", records.len());
    let mut ranges = partition_ranges(&bytes);
    ranges.extend(used_sectors(
        &bytes,
        FSCRYPT_PARTITION.start,
        FSCRYPT_PARTITION.end,
        256,
    ));
    ranges.retain(|&(start, len)| {
        !records
            .iter()
            .any(|&record| start < record + FSCRYPT_BLOCK && record < start + len)
    });
    vec![Target {
        name: "ext-fscrypt.img".into(),
        bytes,
        ranges,
        siblings: Vec::new(),
        open: None,
    }]
}

/// Damages `ext-fscrypt.img` and browses it, unlocking its encrypted folders
/// with their passphrases.
fn check_fscrypt(serial: &Serial, edits: &[Edit], cut: &Cut) -> Seen {
    static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
    let targets = TARGETS.get_or_init(fscrypt_targets);
    let mut seen = Seen::default();
    with_damaged(serial, targets, 0, edits, cut, &mut |path| {
        bounded(|| browse(path, &FSCRYPT_PASSWORDS, &mut seen));
    });
    seen
}

proptest! {
    #![proptest_config(cases())]

    /// Damaged encryption contexts, encrypted names and contents, and the
    /// rest of an ext4 volume with encrypted folders, browsed with the
    /// folders unlocked, are contained.
    #[test]
    fn damaged_ext_encrypted_folders_are_contained(edits in edits(), cut in cut()) {
        let serial = serial();
        let _ = check_fscrypt(&serial, &edits, &cut);
    }

    /// Damaged records of the `fscrypt` tool (policies and protectors) are
    /// refused or parsed, within bounds.
    #[test]
    fn damaged_fscrypt_records_are_contained(
        index in 0_usize..16,
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
        len in any::<prop::sample::Index>(),
    ) {
        use lcmd_formats::archive::vdisk::crypt::fscrypt::protector::{PolicyData, Protector};
        static RECORDS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
        let serial = serial();
        let records = RECORDS.get_or_init(|| {
            let bytes = fixtures::vdisk("ext-fscrypt.img");
            FSCRYPT_PARTITION
                .step_by(FSCRYPT_BLOCK)
                .filter(|&at| fscrypt_record(&bytes, at))
                .map(|at| bytes[at..at + FSCRYPT_BLOCK].to_vec())
                .collect()
        });
        let mut record = records[index % records.len()].clone();
        for (at, value) in &edits {
            let at = at.index(record.len());
            record[at] = *value;
        }
        record.truncate(len.index(record.len() + 1));
        bounded(|| {
            let _ = Protector::parse(&record);
            let _ = PolicyData::parse(&record);
        });
        drop(serial);
    }
}

/// Locked fscrypt folders made by Linux (`fscrypt-kernel-*.img`), listed
/// with no-key names: htree and one-block folders hashed with the volume's
/// seed, a casefolded folder with hashes stored in its entries.
fn fscrypt_kernel_targets() -> Vec<Target> {
    [
        "fscrypt-kernel-md4-signed.img",
        "fscrypt-kernel-casefold.img",
    ]
    .into_iter()
    .map(|name| target(name, |bytes| used_sectors(bytes, 0, bytes.len(), 256)))
    .collect()
}

proptest! {
    #![proptest_config(cases())]

    /// Damaged folders, names and stored hashes of locked encrypted folders,
    /// listed with the kernel's no-key names, are contained.
    #[test]
    fn damaged_ext_no_key_folders_are_contained(
        index in 0_usize..2,
        edits in edits(),
        cut in cut(),
    ) {
        static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
        let targets = TARGETS.get_or_init(fscrypt_kernel_targets);
        let serial = serial();
        let mut seen = Seen::default();
        with_damaged(&serial, targets, index, &edits, &cut, &mut |path| {
            bounded(|| browse(path, &[], &mut seen));
        });
    }
}

// ---------------------------------------------------------------------------
// NTFS files encrypted with EFS.

/// `ntfs-efs.img` with its master file table and the sectors of its `$EFS`
/// streams (found by the user names they hold) weighed most.
fn efs_targets() -> Vec<Target> {
    vec![target("ntfs-efs.img", |bytes| {
        let mut out = ntfs_ranges(bytes, 0);
        let name: Vec<u8> = "lcmd ".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for at in occurrences(bytes, &name, 2) {
            let sector = at - at % 512;
            out.push((sector, 512));
            out.push((sector.saturating_sub(512), 512));
        }
        out
    })]
}

/// An archive file system holding the fixture's certificates (user and
/// recovery agent).
fn efs_vfs() -> ArchiveVfs {
    let vfs = ArchiveVfs::default();
    for (name, password) in [
        ("efs-user.pfx", "Zażółć user"),
        ("efs-recovery.pfx", "recovery password"),
    ] {
        vfs.load_certificate(&fixtures::vdisk(name), password, &CancelToken::default())
            .unwrap();
    }
    vfs
}

/// Damages `ntfs-efs.img` and browses it with the certificates loaded.
fn check_efs(serial: &Serial, edits: &[Edit], cut: &Cut) -> Seen {
    static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();
    let targets = TARGETS.get_or_init(efs_targets);
    let mut seen = Seen::default();
    with_damaged(serial, targets, 0, edits, cut, &mut |path| {
        bounded(|| browse_with(&efs_vfs(), path, &[], &mut seen));
    });
    seen
}

proptest! {
    #![proptest_config(cases())]

    /// Damaged key lists (`$EFS`), file records and encrypted data of an
    /// NTFS volume, browsed and read with the certificates of its files, are
    /// contained.
    #[test]
    fn damaged_ntfs_efs_files_are_contained(edits in edits(), cut in cut()) {
        let serial = serial();
        let _ = check_efs(&serial, &edits, &cut);
    }
}

#[test]
fn the_undamaged_efs_fixture_reads_its_files() {
    let serial = serial();
    let seen = check_efs(&serial, &[], &Cut::None);
    assert!(seen.files >= 9, "{} files", seen.files);
}

#[test]
fn the_undamaged_fscrypt_fixture_unlocks_its_folders() {
    let serial = serial();
    let seen = check_fscrypt(&serial, &[], &Cut::None);
    assert_eq!(seen.unlocked, 4);
    assert!(seen.files > 20, "{} files", seen.files);
}

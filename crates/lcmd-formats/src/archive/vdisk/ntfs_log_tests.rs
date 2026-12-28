//! Volumes left dirty with changes in their log (`ntfs-log.img` with a
//! version 1.1 log and 512-byte clusters, `ntfs-log2.img` with a version 2.0
//! log and 4 KiB clusters, made by `ntfs_log_make.py`): the replay against
//! what ntfs-3g's `ntfsrecover` made of the same volumes, and damaged logs,
//! which must leave the volume as it is on the disk.
#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;
use std::time::Instant;

use super::tests::{scan, sha256};
use super::*;
use crate::archive::vdisk::ntfs::{Overlay, Patched};
use crate::archive::vdisk::test_fixtures as fixtures;

const FIXTURES: [&str; 2] = ["ntfs-log", "ntfs-log2"];
/// The log page size of the fixtures, and the size of their log.
const PAGE: usize = 4096;
const LOG_SIZE: usize = 256 << 10;
/// Redo operations the tests look for.
const UPDATE_RESIDENT_VALUE: u16 = 7;
const SET_BITS: u16 = 21;
const FORGET_TRANSACTION: u16 = 27;
/// The transactions that change `flushed.txt`, create `created.txt` and
/// change `existing.txt`.
const FLUSHED: u32 = 0x10;
const CREATED: u32 = 0x20;
const EXISTING: u32 = 0x28;

/// `name.sha256`: the files of Logged and Moved as `ntfscat` read them from
/// the volume `ntfsrecover` recovered.
fn digests(name: &str) -> Vec<(&'static str, &'static str)> {
    let text = match name {
        "ntfs-log" => include_str!("../../../tests/fixtures/vdisk/ntfs-log.sha256"),
        _ => include_str!("../../../tests/fixtures/vdisk/ntfs-log2.sha256"),
    };
    text.lines()
        .map(|line| line.split_once("  ").expect("digest  path"))
        .map(|(digest, path)| (path, digest))
        .collect()
}

fn opened(volume: &[u8]) -> NtfsFs {
    NtfsFs::open(&mut Cursor::new(volume), volume.len() as u64).unwrap()
}

/// The data of the file at `path`, if it is listed.
fn content(fs: &NtfsFs, volume: &[u8], path: &str) -> Option<Vec<u8>> {
    let entry = scan(fs, volume)
        .into_iter()
        .find(|entry| entry.path == path)?;
    let mut data = Vec::new();
    fs.open_file(
        Box::new(Cursor::new(volume.to_vec())),
        entry.file,
        entry.size,
    )
    .unwrap()
    .read_to_end(&mut data)
    .unwrap();
    Some(data)
}

/// The files (not folders) listed in Logged and Moved.
fn files(fs: &NtfsFs, volume: &[u8]) -> Vec<String> {
    let mut files: Vec<String> = scan(fs, volume)
        .into_iter()
        .filter(|entry| {
            entry.kind == VolumeEntryKind::File
                && (entry.path.starts_with("Logged/") || entry.path.starts_with("Moved/"))
        })
        .map(|entry| entry.path)
        .collect();
    files.sort();
    files
}

/// What the volume shows of a log it ignored: the state on the disk, and a
/// note that says so.
fn assert_on_disk(fs: &NtfsFs, volume: &[u8]) {
    assert!(fs.overlay().is_empty());
    assert_eq!(
        content(fs, volume, "Logged/existing.txt").unwrap(),
        b"existing, before the log\n"
    );
    assert!(content(fs, volume, "Moved/deleted.txt").is_some());
    assert!(content(fs, volume, "Moved/created.txt").is_none());
    let notes = fs.notes();
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].contains("latest changes may be missing"),
        "{notes:?}"
    );
}

/// A fixture image and where its log lies (contiguous: the first restart
/// page, found by its signature).
struct Image {
    bytes: Vec<u8>,
    log: usize,
}

/// A log record found in the image: its page and offset in the page.
#[derive(Clone, Copy, Debug)]
struct Found {
    page: usize,
    at: usize,
    lsn: u64,
}

impl Image {
    fn load(name: &str) -> Self {
        let bytes = fixtures::vdisk(&format!("{name}.img"));
        let log = (0..bytes.len())
            .step_by(512)
            .find(|&at| &bytes[at..at + 4] == b"RSTR")
            .expect("no restart page");
        Self { bytes, log }
    }

    /// Where byte `offset` of log page `page` is stored: the last two bytes
    /// of each sector are in the update sequence array (at 0x1E in restart
    /// pages, 0x28 in record pages).
    fn place(&self, page: usize, offset: usize) -> usize {
        let base = self.log + page * PAGE;
        let usa = if page < 2 { 0x1E } else { 0x28 };
        let (sector, within) = (offset / 512, offset % 512);
        if within >= 510 {
            base + usa + 2 * (sector + 1) + within - 510
        } else {
            base + offset
        }
    }

    fn peek(&self, page: usize, offset: usize, length: usize) -> Vec<u8> {
        (offset..offset + length)
            .map(|at| self.bytes[self.place(page, at)])
            .collect()
    }

    fn poke(&mut self, page: usize, offset: usize, data: &[u8]) {
        for (at, &byte) in (offset..).zip(data) {
            let place = self.place(page, at);
            self.bytes[place] = byte;
        }
    }

    /// Changes both restart pages.
    fn poke_restart(&mut self, offset: usize, data: &[u8]) {
        self.poke(0, offset, data);
        self.poke(1, offset, data);
    }

    fn le64(&self, page: usize, offset: usize) -> u64 {
        u64::from_le_bytes(self.peek(page, offset, 8).try_into().unwrap())
    }

    fn le32(&self, page: usize, offset: usize) -> u32 {
        u32::from_le_bytes(self.peek(page, offset, 4).try_into().unwrap())
    }

    fn le16(&self, page: usize, offset: usize) -> u16 {
        u16::from_le_bytes(self.peek(page, offset, 2).try_into().unwrap())
    }

    /// The bits of an LSN that hold the offset (8-byte units).
    fn offset_bits(&self) -> u32 {
        64 - self.le32(0, 0x30 + 16)
    }

    /// The headers of the log records of the current and the previous lap
    /// that lie whole in their own page (not in a tail page): those whose LSN
    /// names where they lie.
    fn records(&self) -> Vec<Found> {
        let bits = self.offset_bits();
        let current_lap = self.le64(0, 0x30) >> bits;
        let mut found = Vec::new();
        for page in 4..LOG_SIZE / PAGE {
            for at in (0x40..PAGE - 0x50).step_by(8) {
                let lsn = self.le64(page, at);
                let lap = lsn >> bits;
                if ((lsn & ((1 << bits) - 1)) << 3) as usize == page * PAGE + at
                    && (lap == current_lap || lap == current_lap + 1)
                {
                    found.push(Found { page, at, lsn });
                }
            }
        }
        found.sort_by_key(|found| found.lsn);
        found
    }

    /// The first record of `transaction` with the redo operation `redo`.
    fn record(&self, transaction: u32, redo: u16) -> Found {
        self.records()
            .into_iter()
            .find(|found| {
                self.le32(found.page, found.at + 0x24) == transaction
                    && self.le16(found.page, found.at + 0x30) == redo
            })
            .unwrap_or_else(|| panic!("no record {redo} of transaction {transaction:#x}"))
    }
}

/// The replay shows the volume byte for byte as `ntfsrecover` left it
/// (outside the log, which it resets): created, changed, grown, shrunk,
/// renamed and deleted files, the bitmaps, the data written through the log;
/// a change already on the disk is not made again, an uncommitted one not at
/// all.
#[test]
fn replay_shows_what_ntfsrecover_made() {
    for name in FIXTURES {
        let image = Image::load(name);
        let volume = &image.bytes;
        let recovered = fixtures::vdisk(&format!("{name}-recovered.img"));
        let fs = opened(volume);
        assert_eq!(
            fs.log_state(),
            &LogState::Replayed { actions: 27 },
            "{name}"
        );
        let mut patched = volume.clone();
        for (at, sector) in fs.overlay().sectors() {
            let at = at as usize;
            patched[at..at + sector.len()].copy_from_slice(sector);
        }
        let mut changed = 0;
        for sector in (0..volume.len()).step_by(512) {
            if (image.log..image.log + LOG_SIZE).contains(&sector) {
                continue;
            }
            assert!(
                patched[sector..sector + 512] == recovered[sector..sector + 512],
                "{name}: sector {} differs from ntfsrecover's",
                sector / 512
            );
            if volume[sector..sector + 512] != recovered[sector..sector + 512] {
                changed += 1;
            }
        }
        assert!(changed > 10, "{name}: {changed}");
        // What the reader lists and reads, against ntfscat on the recovered
        // volume.
        let digests = digests(name);
        let listed = files(&fs, volume);
        let expected: Vec<&str> = digests.iter().map(|&(path, _)| path).collect();
        assert_eq!(listed, expected, "{name}");
        for (path, digest) in digests {
            let data = content(&fs, volume, path).unwrap();
            assert_eq!(sha256(&data), digest, "{name}: {path}");
        }
        assert_eq!(
            content(&fs, volume, "Logged/existing.txt").unwrap(),
            b"EXISTING, after the log!\n"
        );
        assert_eq!(
            content(&fs, volume, "Logged/flushed.txt").unwrap(),
            b"flushed, and grown by the log\n"
        );
        assert_eq!(
            content(&fs, volume, "Moved/renamed.txt").unwrap(),
            b"renamed by the log\n"
        );
        // The same volume without the replay lists other files.
        let disk = NtfsFs {
            overlay: Arc::new(Overlay::default()),
            ..opened(volume)
        };
        assert_ne!(files(&disk, volume), listed);
    }
}

/// A replayed log says so, without the warning of missing changes; a clean
/// volume says nothing.
#[test]
fn notes_say_whether_the_log_was_replayed() {
    let volume = Image::load("ntfs-log").bytes;
    let notes = opened(&volume).notes();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("committed changes"), "{notes:?}");
    assert!(!notes[0].contains("may be missing"), "{notes:?}");
    // Through the driver too (what the preview shows).
    assert_eq!(
        NtfsDriver.notes(&mut Cursor::new(&volume), volume.len() as u64),
        notes
    );
    let clean = fixtures::vdisk("ntfs-meta.img");
    let fs = opened(&clean);
    assert_eq!(fs.log_state(), &LogState::Clean);
    assert_eq!(fs.notes(), Vec::<String>::new());
    // A restart area that says the volume was unmounted cleanly.
    let mut image = Image::load("ntfs-log");
    let flags = image.le16(0, 0x30 + 14) | 2;
    image.poke_restart(0x30 + 14, &flags.to_le_bytes());
    let fs = opened(&image.bytes);
    assert_eq!(fs.log_state(), &LogState::Clean);
    assert!(fs.overlay().is_empty());
}

/// A transaction without its `ForgetTransaction` record did not commit: its
/// changes are not shown, the others are (two actions fewer: the change and
/// the `ForgetTransaction` record).
#[test]
fn uncommitted_transactions_are_not_replayed() {
    for name in FIXTURES {
        let mut image = Image::load(name);
        let forget = image.record(EXISTING, FORGET_TRANSACTION);
        image.poke(forget.page, forget.at + 0x30, &[0; 4]);
        let fs = opened(&image.bytes);
        assert_eq!(
            fs.log_state(),
            &LogState::Replayed { actions: 25 },
            "{name}"
        );
        let volume = &image.bytes;
        assert_eq!(
            content(&fs, volume, "Logged/existing.txt").unwrap(),
            b"existing, before the log\n"
        );
        assert_eq!(
            content(&fs, volume, "Logged/grow.txt").unwrap(),
            b"grown by the log to a longer text\n"
        );
    }
}

/// Operations the replay does not know, and pairs of redo and undo
/// operations that do not belong together, make it ignore the whole log.
#[test]
fn unknown_operations_ignore_the_log() {
    for (redo, undo) in [(None, Some(2_u16)), (Some(26_u16), None), (Some(40), None)] {
        let mut image = Image::load("ntfs-log");
        let update = image.record(EXISTING, UPDATE_RESIDENT_VALUE);
        if let Some(redo) = redo {
            image.poke(update.page, update.at + 0x30, &redo.to_le_bytes());
        }
        if let Some(undo) = undo {
            image.poke(update.page, update.at + 0x32, &undo.to_le_bytes());
        }
        let fs = opened(&image.bytes);
        let LogState::Ignored(reason) = fs.log_state() else {
            panic!("{redo:?}/{undo:?}: {:?}", fs.log_state());
        };
        if redo != Some(40) {
            assert!(reason.contains("not replayed"), "{reason}");
        }
        assert_on_disk(&fs, &image.bytes);
    }
}

/// Damaged log records (lengths, counts and offsets past the record, the
/// buffer or the volume) make the replay ignore the log, quickly.
#[test]
fn damaged_records_ignore_the_log() {
    // (field offset in the record, value)
    let patches: [(usize, &[u8]); 8] = [
        // client_data_length: huge, and past the largest record.
        (0x18, &0xFFFF_FFF8_u32.to_le_bytes()),
        (0x18, &0x0001_0000_u32.to_le_bytes()),
        // record_type unknown.
        (0x20, &7_u32.to_le_bytes()),
        // redo_length past the file record.
        (0x36, &0xFFF0_u16.to_le_bytes()),
        // lcns_to_follow huge.
        (0x3E, &0xFFFF_u16.to_le_bytes()),
        // record_offset and cluster_index past the buffer of the clusters
        // (the index counts only in records smaller than a cluster).
        (0x40, &0xFFF8_u16.to_le_bytes()),
        (0x44, &0xFFFF_u16.to_le_bytes()),
        // The cluster past the volume.
        (0x50, &(1_u64 << 40).to_le_bytes()),
    ];
    for name in FIXTURES {
        for (field, value) in patches {
            if field == 0x44 && name == "ntfs-log" {
                continue;
            }
            let mut image = Image::load(name);
            let update = image.record(EXISTING, UPDATE_RESIDENT_VALUE);
            image.poke(update.page, update.at + field, value);
            let started = Instant::now();
            let fs = opened(&image.bytes);
            assert!(started.elapsed().as_secs() < 10, "{name}: {field:#x}");
            assert!(
                matches!(fs.log_state(), LogState::Ignored(_)),
                "{name}: {field:#x}: {:?}",
                fs.log_state()
            );
            assert_on_disk(&fs, &image.bytes);
        }
        // A bitmap change past the clusters of its record.
        let mut image = Image::load(name);
        let set = image.record(CREATED, SET_BITS);
        let data = set.at + 0x30 + usize::from(image.le16(set.page, set.at + 0x34));
        image.poke(set.page, data + 4, &0x7FFF_FFFF_u32.to_le_bytes());
        let fs = opened(&image.bytes);
        assert!(matches!(fs.log_state(), LogState::Ignored(_)), "{name}");
        assert_on_disk(&fs, &image.bytes);
    }
}

/// Redo data past the end of its log record writes zeros, as ntfsrecover
/// does ("sometimes there is no redo data").
#[test]
fn missing_redo_data_writes_zeros() {
    let mut image = Image::load("ntfs-log");
    let update = image.record(EXISTING, UPDATE_RESIDENT_VALUE);
    image.poke(update.page, update.at + 0x34, &0xFFF0_u16.to_le_bytes());
    let fs = opened(&image.bytes);
    assert_eq!(fs.log_state(), &LogState::Replayed { actions: 27 });
    assert_eq!(
        content(&fs, &image.bytes, "Logged/existing.txt").unwrap(),
        [0; 25]
    );
}

/// Damaged restart areas (overlapping the update sequence array or the
/// client array, huge counts, sizes that do not fit, LSNs where no record
/// lies or past the end of the log) make the replay ignore the log; one
/// good restart page is enough.
#[test]
fn damaged_restart_areas_ignore_the_log() {
    let area = 0x30;
    let image = Image::load("ntfs-log");
    let last = image.records().last().unwrap().lsn;
    let patches: Vec<(usize, Vec<u8>)> = vec![
        // restart_area_offset: over the update sequence array, past the
        // first sector.
        (0x18, 0x20_u16.to_le_bytes().to_vec()),
        (0x18, 0x1F8_u16.to_le_bytes().to_vec()),
        // system_page_size and log_page_size.
        (0x10, 0x0010_0000_u32.to_le_bytes().to_vec()),
        (0x14, 3_u32.to_le_bytes().to_vec()),
        // log_clients huge; client_free_list and client_in_use_list past it.
        (area + 8, 0xFFFF_u16.to_le_bytes().to_vec()),
        (area + 10, 5_u16.to_le_bytes().to_vec()),
        (area + 12, 5_u16.to_le_bytes().to_vec()),
        // seq_number_bits that do not fit the file size; a huge file size.
        (area + 16, 40_u32.to_le_bytes().to_vec()),
        (area + 24, u64::MAX.to_le_bytes().to_vec()),
        // client_array_offset and restart_area_length: the client array over
        // the restart area, past the area, past the first sector.
        (area + 22, 0x10_u16.to_le_bytes().to_vec()),
        (area + 20, 0x20_u16.to_le_bytes().to_vec()),
        (area + 22, 0x1F0_u16.to_le_bytes().to_vec()),
        // log_record_header_length and log_page_data_offset.
        (area + 36, 0x40_u16.to_le_bytes().to_vec()),
        (area + 38, 0x2000_u16.to_le_bytes().to_vec()),
        // The oldest LSN of the client: where no record lies, past the log,
        // zero.
        (0x70, (last + 1).to_le_bytes().to_vec()),
        (0x70, u64::MAX.to_le_bytes().to_vec()),
        (0x70, 0_u64.to_le_bytes().to_vec()),
        // An unknown version.
        (0x1C, 3_u16.to_le_bytes().to_vec()),
        // The current LSN after the last record (the newer restart page
        // counts: last).
        (area, (last + (1 << 40)).to_le_bytes().to_vec()),
    ];
    for (offset, value) in patches {
        let mut image = Image::load("ntfs-log");
        image.poke_restart(offset, &value);
        let fs = opened(&image.bytes);
        assert!(
            matches!(fs.log_state(), LogState::Ignored(_)),
            "{offset:#x} = {value:?}: {:?}",
            fs.log_state()
        );
        assert_on_disk(&fs, &image.bytes);
        if offset == area {
            continue;
        }
        // With the first restart page good, the log is replayed.
        let mut one = Image::load("ntfs-log");
        one.poke(1, offset, &value);
        assert_eq!(
            opened(&one.bytes).log_state(),
            &LogState::Replayed { actions: 27 },
            "{offset:#x}"
        );
    }
    // Both restart pages wiped out (all 0xFF, as ntfs-3g leaves them):
    // nothing to replay.
    let mut image = Image::load("ntfs-log");
    let log = image.log;
    image.bytes[log..log + 2 * PAGE].fill(0xFF);
    assert_eq!(opened(&image.bytes).log_state(), &LogState::Clean);
    // Both restart pages with a wrong signature.
    let mut image = Image::load("ntfs-log");
    image.poke_restart(0, b"XXXX");
    assert!(matches!(
        opened(&image.bytes).log_state(),
        LogState::Ignored(_)
    ));
}

/// A walk of the log ends: when the pages it has not reached in this lap
/// carry LSNs of the current lap (so the log seems to go on all the way
/// round), when a record runs into pages written before it, and when the
/// update sequence of a page is wrong.
#[test]
fn log_walks_end() {
    for name in FIXTURES {
        let mut image = Image::load(name);
        let bits = image.offset_bits();
        let current_lap = image.le64(0, 0x30) >> bits;
        let mut moved = 0;
        for page in 4..LOG_SIZE / PAGE {
            let lsn = image.le64(page, 0x40);
            if lsn >> bits == current_lap - 1
                && ((lsn & ((1 << bits) - 1)) << 3) as usize == page * PAGE + 0x40
            {
                let lsn = lsn + (2 << bits);
                image.poke(page, 0x40, &lsn.to_le_bytes());
                // The newest LSNs of the page too.
                image.poke(page, 8, &lsn.to_le_bytes());
                image.poke(page, 0x20, &lsn.to_le_bytes());
                moved += 1;
            }
        }
        assert!(moved > 10, "{name}: {moved}");
        let started = Instant::now();
        let fs = opened(&image.bytes);
        assert!(started.elapsed().as_secs() < 10);
        assert_eq!(
            fs.log_state(),
            &LogState::Replayed { actions: 27 },
            "{name}"
        );
    }
    // A record as long as the largest one, running into pages written
    // before it, and a page whose update sequence is wrong (torn): the log
    // ends there, so that transaction and the later ones did not commit.
    for torn in [false, true] {
        let mut image = Image::load("ntfs-log");
        let update = image.record(EXISTING, UPDATE_RESIDENT_VALUE);
        if torn {
            let place = image.log + update.page * PAGE + 510;
            image.bytes[place] ^= 0xFF;
        } else {
            image.poke(update.page, update.at + 0x18, &0xFFC0_u32.to_le_bytes());
        }
        let fs = opened(&image.bytes);
        match *fs.log_state() {
            LogState::Replayed { actions } => assert!(actions < 27, "{actions}"),
            // The page holds the first record (the restart area's): nothing
            // to start from.
            LogState::Ignored(_) if torn => assert!(fs.overlay().is_empty()),
            ref other => panic!("torn {torn}: {other:?}"),
        }
        assert_eq!(
            content(&fs, &image.bytes, "Logged/existing.txt").unwrap(),
            b"existing, before the log\n"
        );
        assert!(content(&fs, &image.bytes, "Moved/deleted.txt").is_some());
    }
}

/// A file record already on the disk (its LSN at least the record's) is not
/// changed again.
#[test]
fn records_on_the_disk_are_not_changed_again() {
    let image = Image::load("ntfs-log");
    let fs = opened(&image.bytes);
    assert_eq!(
        content(&fs, &image.bytes, "Logged/flushed.txt").unwrap(),
        b"flushed, and grown by the log\n"
    );
    // The clusters (512 bytes) of the file record the change names.
    let flushed = image.record(FLUSHED, UPDATE_RESIDENT_VALUE);
    let lcn = image.le64(flushed.page, flushed.at + 0x50);
    let changed: Vec<u64> = fs.overlay().sectors().map(|(at, _)| at).collect();
    for at in [lcn * 512, lcn * 512 + 512] {
        assert!(!changed.contains(&at), "{at:#x} in {changed:x?}");
    }
}

/// The patched view reads changed sectors from the overlay and every other
/// byte from the volume, in reads of any size and from any position.
#[test]
fn patched_reads_combine_overlay_and_volume() {
    let volume: Vec<u8> = (0..4096_u32).map(|n| (n % 251) as u8).collect();
    let overlay = Overlay::from_sectors([(512, vec![0xAA; 512]), (1536, vec![0xBB; 512])]);
    let mut expected = volume.clone();
    expected[512..1024].fill(0xAA);
    expected[1536..2048].fill(0xBB);
    let overlay = Arc::new(overlay);
    for piece in [1, 7, 100, 512, 513, 4096] {
        for start in [0, 1, 511, 512, 1000, 1535, 2047, 4095] {
            let mut patched = Patched::new(Cursor::new(volume.clone()), overlay.clone());
            patched.seek(SeekFrom::Start(start)).unwrap();
            let mut out = Vec::new();
            let mut buffer = vec![0; piece];
            loop {
                let count = patched.read(&mut buffer).unwrap();
                if count == 0 {
                    break;
                }
                out.extend_from_slice(&buffer[..count]);
            }
            assert_eq!(out, expected[start as usize..], "{piece} from {start}");
        }
    }
    let mut patched = Patched::new(Cursor::new(volume), overlay);
    assert_eq!(patched.seek(SeekFrom::End(-512)).unwrap(), 3584);
    assert_eq!(patched.seek(SeekFrom::Current(-2048)).unwrap(), 1536);
    let mut byte = [0];
    patched.read_exact(&mut byte).unwrap();
    assert_eq!(byte, [0xBB]);
    assert!(patched.seek(SeekFrom::Current(-4096)).is_err());
}

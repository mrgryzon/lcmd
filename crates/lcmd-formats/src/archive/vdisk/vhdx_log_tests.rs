//! VHDX log replay: images with logs of one and three entries (built from the
//! specification over a qemu-made image) open in their logged state, a torn
//! final entry is ignored, older and foreign sequences are not replayed, the
//! bounds refuse what they should, writing replays first, and damaged logs
//! never panic.
#![allow(clippy::cast_possible_truncation)]

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, OnceLock};

use proptest::prelude::*;

use super::super::device::{DiskWriter, ImageFile};
use super::super::test_fixtures as fixtures;
use super::super::tests::{check_bounded, files, message, open};
use super::super::vm_builder::{
    self as builder, BuiltLog, HEADER_1, HEADER_2, HEADER_BYTES, LogEntry, LogWrite,
};
use super::super::{Category, ContainerKind, DiskError, LOG_MESSAGE, open_disk};
use super::{LIMITS, Limits, replay, replayed};

const KIND: ContainerKind = ContainerKind::VHDX;
const MIB: usize = 1 << 20;
const SECTOR: usize = 4096;
const GUID: [u8; 16] = [
    0x10, 0x32, 0x54, 0x76, 0x98, 0xBA, 0xDC, 0xFE, 0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF,
];

/// An image file in memory.
#[derive(Clone)]
struct Memory(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Memory {
    fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Cursor::new(bytes))))
    }

    fn contents(&self) -> Vec<u8> {
        self.0.lock().unwrap().get_ref().clone()
    }
}

impl Read for Memory {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.lock().unwrap().read(buffer)
    }
}

impl Seek for Memory {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.0.lock().unwrap().seek(from)
    }
}

impl Write for Memory {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Memory {
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The logical disk of the image `bytes`.
fn logical(bytes: &[u8]) -> Vec<u8> {
    let mut cursor = Cursor::new(bytes);
    let disk = open_disk(&mut cursor, bytes.len() as u64, KIND).unwrap();
    let mut out = Vec::new();
    disk.reader(Cursor::new(bytes))
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// `bytes` with `data` written at logical byte `offset` through lcmd.
fn written(bytes: &[u8], offset: u64, data: &[u8]) -> Vec<u8> {
    let len = bytes.len() as u64;
    let disk = open_disk(&mut Cursor::new(bytes), len, KIND).unwrap();
    let file = Memory::new(bytes.to_vec());
    let mut writer = DiskWriter::open(Box::new(file.clone()), len, &disk).unwrap();
    writer.seek(SeekFrom::Start(offset)).unwrap();
    writer.write_all(data).unwrap();
    writer.sync().unwrap();
    file.contents()
}

/// `bytes` with a zero `LogGuid` in both headers: the logged state as a
/// cleanly closed image.
fn closed(bytes: &[u8]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    for at in [HEADER_1, HEADER_2] {
        bytes[at + 48..at + 64].fill(0);
        builder::fix_vhdx_checksum(&mut bytes, at, HEADER_BYTES);
    }
    bytes
}

fn marked(seed: u8) -> Vec<u8> {
    (0..SECTOR)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

/// A qemu-made dynamic image changed by lcmd (two new blocks and their BAT
/// entries) as Hyper-V leaves it when it stops before applying its log: the
/// payload and the grown file are there, but the BAT sectors still hold
/// their old bytes, and the headers are the old ones.
pub(in super::super) struct Scenario {
    /// The image as lcmd wrote it, closed cleanly.
    pub new: Vec<u8>,
    /// The image with the old BAT sectors, without a log yet.
    pub dirty: Vec<u8>,
    /// The new BAT sectors.
    pub bat: Vec<LogWrite>,
    /// An unused sector of the metadata region (for writes that only the
    /// log makes).
    pub spare: u64,
}

pub(in super::super) fn scenario() -> &'static Scenario {
    static SCENARIO: OnceLock<Scenario> = OnceLock::new();
    SCENARIO.get_or_init(|| {
        let old = fixtures::vdisk("qcow2-mbr.vhdx");
        let size = logical(&old).len() as u64;
        // Block 2 and the last block are not in the image.
        let new = written(&old, 2 * MIB as u64 + 12_345, &marked(1)[..3000]);
        let new = written(&new, size - 600, &marked(2)[..600]);
        assert_eq!(new.len(), old.len() + 2 * MIB, "two new blocks");
        let mut dirty = new.clone();
        // The old headers (the writer's new write GUIDs are header updates,
        // which never go through the log).
        dirty[..MIB].copy_from_slice(&old[..MIB]);
        // qemu's layout: log, BAT and metadata region, 1 MiB each.
        let table = 192 * 1024;
        assert_eq!(old[table + 16..table + 20], [0x66, 0x77, 0xC2, 0x2D]);
        let bat_at = u64::from_le_bytes(old[table + 32..table + 40].try_into().unwrap()) as usize;
        assert_eq!(builder::vhdx_log_region(&old), (MIB, MIB));
        let mut bat = Vec::new();
        for at in (bat_at..bat_at + MIB).step_by(SECTOR) {
            if old[at..at + SECTOR] != new[at..at + SECTOR] {
                dirty[at..at + SECTOR].copy_from_slice(&old[at..at + SECTOR]);
                bat.push(LogWrite::Data {
                    offset: at as u64,
                    sector: new[at..at + SECTOR].to_vec(),
                });
            }
        }
        assert!(!bat.is_empty());
        let spare = bat_at + MIB + 512 * 1024;
        assert!(dirty[spare..spare + 2 * SECTOR].iter().all(|b| *b == 0));
        Scenario {
            new,
            dirty,
            bat,
            spare: spare as u64,
        }
    })
}

fn entry(scenario: &Scenario, writes: Vec<LogWrite>) -> LogEntry {
    let len = scenario.dirty.len() as u64;
    LogEntry {
        writes,
        flushed: len,
        last: len,
        torn: false,
    }
}

/// One entry: the new BAT sectors and a marked spare sector.
fn one_entry(scenario: &Scenario) -> Vec<LogEntry> {
    let mut writes = scenario.bat.clone();
    writes.push(LogWrite::Data {
        offset: scenario.spare,
        sector: marked(7),
    });
    vec![entry(scenario, writes)]
}

/// The offsets of the BAT sectors the scenario changes.
fn bat_offsets(scenario: &Scenario) -> Vec<u64> {
    scenario
        .bat
        .iter()
        .map(|write| match write {
            LogWrite::Data { offset, .. } | LogWrite::Zero { offset, .. } => *offset,
        })
        .collect()
}

/// Three entries: the old BAT sectors and a spare sector, then zeros over
/// both, then the new BAT sectors and the next spare sector.
fn three_entries(scenario: &Scenario) -> Vec<LogEntry> {
    let offsets = bat_offsets(scenario);
    let mut first: Vec<LogWrite> = offsets
        .iter()
        .map(|&offset| LogWrite::Data {
            offset,
            sector: scenario.dirty[offset as usize..offset as usize + SECTOR].to_vec(),
        })
        .collect();
    first.push(LogWrite::Data {
        offset: scenario.spare,
        sector: marked(3),
    });
    let mut second: Vec<LogWrite> = offsets
        .iter()
        .map(|&offset| LogWrite::Zero {
            offset,
            len: SECTOR as u64,
        })
        .collect();
    second.push(LogWrite::Zero {
        offset: scenario.spare,
        len: 2 * SECTOR as u64,
    });
    let mut third = scenario.bat.clone();
    third.push(LogWrite::Data {
        offset: scenario.spare + SECTOR as u64,
        sector: marked(9),
    });
    vec![
        entry(scenario, first),
        entry(scenario, second),
        entry(scenario, third),
    ]
}

/// The dirty image with `entries` in its log from log offset `start`.
fn logged(scenario: &Scenario, start: usize, entries: &[LogEntry]) -> (Vec<u8>, BuiltLog) {
    let mut bytes = scenario.dirty.clone();
    let log = builder::vhdx_log(&mut bytes, GUID, start, 1, entries);
    (bytes, log)
}

/// Images with a log, for the interrupted-write tests: (name, image, whether
/// a change needs new blocks). The one-entry log enters the new blocks into
/// the BAT; a log that only writes a spare sector leaves the old BAT, so the
/// change appends blocks after the replay.
pub(in super::super) fn logged_images() -> Vec<(&'static str, Vec<u8>, bool)> {
    let scenario = scenario();
    let spare = vec![entry(
        scenario,
        vec![LogWrite::Data {
            offset: scenario.spare,
            sector: marked(4),
        }],
    )];
    vec![
        (
            "one-entry log",
            logged(scenario, 0, &one_entry(scenario)).0,
            false,
        ),
        ("spare-sector log", logged(scenario, 0, &spare).0, true),
    ]
}

#[test]
fn a_one_entry_log_opens_in_its_logged_state() {
    let scenario = scenario();
    let entries = one_entry(scenario);
    for start in [0, 64 * 1024, MIB - SECTOR] {
        let (bytes, _) = logged(scenario, start, &entries);
        // The file reads as the log says (the last start wraps the entry
        // around the end of the log).
        let expected = builder::apply_log(&bytes, &entries);
        assert!(replayed(&bytes).unwrap() == expected, "start {start}");
        // The disk and its files are those lcmd wrote.
        assert!(logical(&bytes) == logical(&scenario.new), "start {start}");
        assert_eq!(files(&bytes, KIND, 0), files(&scenario.new, KIND, 0));
        assert!(logical(&closed(&expected)) == logical(&scenario.new));
    }
    // Without the log, the dirty image would have lost the new blocks.
    assert!(logical(&closed(&scenario.dirty)) != logical(&scenario.new));
}

#[test]
fn a_three_entry_log_replays_in_order() {
    let scenario = scenario();
    let entries = three_entries(scenario);
    let (bytes, _) = logged(scenario, 0, &entries);
    let expected = builder::apply_log(&bytes, &entries);
    let state = replayed(&bytes).unwrap();
    assert!(state == expected);
    let spare = scenario.spare as usize;
    // Zeroed by the second entry, then the next sector written by the third.
    assert!(state[spare..spare + SECTOR].iter().all(|byte| *byte == 0));
    assert_eq!(state[spare + SECTOR..spare + 2 * SECTOR], marked(9)[..]);
    assert!(logical(&bytes) == logical(&scenario.new));
    assert_eq!(files(&bytes, KIND, 0), files(&scenario.new, KIND, 0));
}

#[test]
fn a_torn_final_entry_is_ignored() {
    let scenario = scenario();
    let mut entries = three_entries(scenario);
    entries[2].torn = true;
    let (bytes, _) = logged(scenario, 0, &entries);
    let expected = builder::apply_log(&bytes, &entries[..2]);
    let state = replayed(&bytes).unwrap();
    assert!(state == expected);
    // The BAT sectors are zero (no block present), the spare sectors too.
    let spare = scenario.spare as usize;
    assert!(
        state[spare..spare + 2 * SECTOR]
            .iter()
            .all(|byte| *byte == 0)
    );
    assert!(logical(&bytes) == logical(&closed(&expected)));
    assert!(logical(&bytes) != logical(&scenario.new));
    // A damaged byte instead of a missing sector: the same.
    let (mut bytes, log) = logged(scenario, 0, &three_entries(scenario));
    let last = *log.entries[2].last().unwrap();
    bytes[last + 100] ^= 0x55;
    assert!(replayed(&bytes).unwrap() == builder::apply_log(&bytes, &entries[..2]));
}

#[test]
fn only_the_newest_sequence_of_the_log_guid_is_replayed() {
    let scenario = scenario();
    let entries = one_entry(scenario);
    let other = vec![entry(
        scenario,
        vec![LogWrite::Data {
            offset: scenario.spare + SECTOR as u64,
            sector: marked(5),
        }],
    )];
    // The active sequence numbered from 100, an older one (50) further on.
    let mut bytes = scenario.dirty.clone();
    builder::vhdx_log(&mut bytes, GUID, 0, 100, &entries);
    builder::vhdx_log(&mut bytes, GUID, 512 * 1024, 50, &other);
    assert!(replayed(&bytes).unwrap() == builder::apply_log(&bytes, &entries));
    // A newer sequence of another log GUID (another session): not replayed.
    let mut foreign = scenario.dirty.clone();
    builder::vhdx_log(&mut foreign, [9; 16], 512 * 1024, 500, &other);
    builder::vhdx_log(&mut foreign, GUID, 0, 100, &entries);
    assert!(replayed(&foreign).unwrap() == builder::apply_log(&foreign, &entries));
    // A newer sequence of the same GUID is replayed, alone.
    let mut newer = scenario.dirty.clone();
    builder::vhdx_log(&mut newer, GUID, 0, 100, &entries);
    builder::vhdx_log(&mut newer, GUID, 512 * 1024, 500, &other);
    assert!(replayed(&newer).unwrap() == builder::apply_log(&newer, &other));
}

#[test]
fn a_head_whose_tail_lies_outside_its_sequence_is_not_valid() {
    let scenario = scenario();
    let (mut bytes, log) = logged(scenario, 0, &one_entry(scenario));
    let first = log.entries[0][0];
    // The tail names an offset where no entry of the sequence starts.
    bytes[first + 12..first + 16].copy_from_slice(&(512 * 1024_u32).to_le_bytes());
    log.fix_checksums(&mut bytes);
    assert_eq!(
        message(open(&bytes, KIND)),
        "the VHDX log has no valid entries"
    );
}

fn replay_with(bytes: &[u8], limits: &Limits) -> Result<Option<super::Overlay>, DiskError> {
    let mut cursor = Cursor::new(bytes);
    let (_, header) = super::super::vhdx::current_header(&mut cursor, bytes.len() as u64).unwrap();
    replay(&mut cursor, bytes.len() as u64, &header, limits)
}

#[test]
fn damaged_logs_and_logs_past_the_bounds_are_refused() {
    let scenario = scenario();
    let entries = one_entry(scenario);
    // A log GUID without entries.
    let mut empty = scenario.dirty.clone();
    builder::vhdx_log(&mut empty, GUID, 0, 1, &[]);
    assert_eq!(
        message(open(&empty, KIND)),
        "the VHDX log has no valid entries"
    );
    // A file cut off below FlushedFileOffset.
    let mut cut = entries.clone();
    cut[0].flushed = scenario.dirty.len() as u64 + MIB as u64;
    cut[0].last = cut[0].flushed;
    let (bytes, _) = logged(scenario, 0, &cut);
    assert_eq!(
        message(open(&bytes, KIND)),
        "the VHDX image is shorter than its log says; it was cut off"
    );
    // Writes over the headers or the log itself.
    for offset in [64 * 1024, MIB as u64] {
        let write = LogWrite::Data {
            offset,
            sector: marked(1),
        };
        let (bytes, _) = logged(scenario, 0, &[entry(scenario, vec![write])]);
        assert_eq!(
            message(open(&bytes, KIND)),
            "the VHDX log writes over the image headers or over itself"
        );
    }
    // Writes past LastFileOffset.
    let far = scenario.dirty.len() as u64 + 8 * MIB as u64;
    let write = LogWrite::Zero {
        offset: far,
        len: SECTOR as u64,
    };
    let (bytes, _) = logged(scenario, 0, &[entry(scenario, vec![write])]);
    assert_eq!(
        message(open(&bytes, KIND)),
        "the VHDX log writes far past the end of the image"
    );
    // A log version other than 0.
    let (mut bytes, _) = logged(scenario, 0, &entries);
    for at in [HEADER_1, HEADER_2] {
        bytes[at + 64] = 1;
        builder::fix_vhdx_checksum(&mut bytes, at, HEADER_BYTES);
    }
    assert_eq!(message(open(&bytes, KIND)), "unsupported VHDX log version");
    // A log or an overlay larger than allowed is refused through the
    // diagnosis, with its item.
    let (bytes, _) = logged(scenario, 0, &entries);
    for (limits, item) in [
        (
            Limits {
                log_bytes: MIB as u64 / 2,
                ..LIMITS
            },
            "LogLength",
        ),
        (
            Limits {
                overlay_bytes: 2 * SECTOR as u64,
                ..LIMITS
            },
            "log overlay",
        ),
    ] {
        match replay_with(&bytes, &limits) {
            Err(DiskError::Refused(refusal)) => {
                assert_eq!(refusal.message, LOG_MESSAGE);
                assert_eq!(refusal.category, Category::Features);
                assert_eq!(refusal.items[0].name, item);
            }
            other => panic!("{other:?}"),
        }
    }
    // Growth past the bound.
    let mut grown = entries.clone();
    grown[0].last = scenario.dirty.len() as u64 + 4 * MIB as u64;
    let (bytes, _) = logged(scenario, 0, &grown);
    let limits = Limits {
        growth: 2 * MIB as u64,
        ..LIMITS
    };
    assert!(replay_with(&bytes, &limits).is_err());
    assert!(replay_with(&bytes, &LIMITS).is_ok());
}

#[test]
fn a_log_may_extend_the_file() {
    let scenario = scenario();
    let len = scenario.dirty.len();
    // The file lost its last MiB (the last new block was never flushed);
    // the log extends it to LastFileOffset again, and the block reads as
    // zeros.
    let mut entries = one_entry(scenario);
    entries[0].flushed = (len - MIB) as u64;
    let mut short = scenario.dirty[..len - MIB].to_vec();
    builder::vhdx_log(&mut short, GUID, 0, 1, &entries);
    let state = replayed(&short).unwrap();
    assert_eq!(state.len(), len);
    assert!(state == builder::apply_log(&short, &entries));
    let disk = logical(&short);
    let new = logical(&scenario.new);
    assert!(disk[disk.len() - 600..].iter().all(|byte| *byte == 0));
    assert!(disk[..disk.len() - MIB] == new[..new.len() - MIB]);
}

#[test]
fn a_log_claiming_long_entries_everywhere_is_bounded() {
    let scenario = scenario();
    let (mut bytes, _) = logged(scenario, 0, &one_entry(scenario));
    let (log, log_len) = builder::vhdx_log_region(&bytes);
    // Every sector an entry header for an entry as long as the log, with a
    // wrong checksum: each would read the whole log.
    for at in (log..log + log_len).step_by(SECTOR) {
        let sector = &mut bytes[at..at + SECTOR];
        sector.fill(0);
        sector[..4].copy_from_slice(b"loge");
        sector[8..12].copy_from_slice(&(log_len as u32).to_le_bytes());
        sector[16..24].copy_from_slice(&1_u64.to_le_bytes());
        sector[32..48].copy_from_slice(&GUID);
    }
    assert_eq!(message(open(&bytes, KIND)), "the VHDX log is damaged");
    check_bounded(&bytes, KIND);
}

/// Opening a writer and reading through it replay nothing; reads see the
/// logged state; the first change replays the log into the file, then
/// writes both headers with a zero `LogGuid`.
#[test]
fn writing_replays_the_log_first() {
    let scenario = scenario();
    for entries in [one_entry(scenario), three_entries(scenario)] {
        let (bytes, _) = logged(scenario, 0, &entries);
        let expected = builder::apply_log(&bytes, &entries);
        let len = bytes.len() as u64;
        let disk = open_disk(&mut Cursor::new(&bytes[..]), len, KIND).unwrap();
        let file = Memory::new(bytes.clone());
        let mut writer = DiskWriter::open(Box::new(file.clone()), len, &disk).unwrap();
        let mut all = Vec::new();
        writer.read_to_end(&mut all).unwrap();
        assert!(all == logical(&scenario.new));
        assert!(file.contents() == bytes, "reading writes nothing");
        writer.seek(SeekFrom::Start(2 * MIB as u64 + 100)).unwrap();
        writer.write_all(b"changed").unwrap();
        writer.sync().unwrap();
        let after = file.contents();
        for at in [HEADER_1, HEADER_2] {
            assert!(after[at + 48..at + 64].iter().all(|byte| *byte == 0));
        }
        assert!(replayed(&after).is_none());
        // The BAT and metadata region are the logged ones.
        assert!(after[2 * MIB..4 * MIB] == expected[2 * MIB..4 * MIB]);
        let mut want = logical(&scenario.new);
        want[2 * MIB + 100..2 * MIB + 107].copy_from_slice(b"changed");
        assert!(logical(&after) == want);
        // Readers of the disk see the change through the writer's map.
        let mut again = Vec::new();
        disk.with_map(writer.snapshot().unwrap())
            .reader(Cursor::new(after.clone()))
            .read_to_end(&mut again)
            .unwrap();
        assert!(again == want);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random changes to the log (checksums fixed or not) and cuts of the
    /// file never panic and stay bounded.
    #[test]
    fn corrupted_logs_never_panic(
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..16,
        ),
        fix in any::<bool>(),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let scenario = scenario();
        let (mut bytes, log) = logged(scenario, MIB - 2 * SECTOR, &three_entries(scenario));
        let sectors: Vec<usize> = log.entries.iter().flatten().copied().collect();
        for (sector, at, value) in edits {
            let sector = sectors[sector.index(sectors.len())];
            bytes[sector + at.index(SECTOR)] = value;
        }
        if fix {
            log.fix_checksums(&mut bytes);
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes, KIND);
    }

    /// Damage to the final entry leaves the state of the two before it (or
    /// of all three, when the damage changes nothing).
    #[test]
    fn a_damaged_final_entry_is_ignored(
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..4,
        ),
    ) {
        let scenario = scenario();
        let entries = three_entries(scenario);
        let (mut bytes, log) = logged(scenario, 0, &entries);
        let original = bytes.clone();
        let sectors = &log.entries[2];
        for (sector, at, value) in edits {
            let sector = sectors[sector.index(sectors.len())];
            bytes[sector + at.index(SECTOR)] = value;
        }
        let state = replayed(&bytes).unwrap();
        if bytes == original {
            prop_assert!(state == builder::apply_log(&bytes, &entries));
        } else {
            prop_assert!(state == builder::apply_log(&bytes, &entries[..2]));
        }
    }
}

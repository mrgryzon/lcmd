//! Internal snapshots of QCOW2 images below the archive layer: the snapshot
//! table of the qemu-made fixture `qcow2-internal.qcow2` (three snapshots)
//! is listed and each snapshot opens as its own disk; damaged tables
//! (overlapping, outside the file, huge counts, bad L1 sizes and offsets)
//! refuse the snapshots with the reason while the current state still
//! reads; random damage to the table never panics.
use std::io::{Cursor, Read};

use proptest::prelude::*;

use super::super::test_fixtures;
use super::*;

/// A change to an image.
type Edit = Box<dyn Fn(&mut Vec<u8>)>;

const FIXTURE: &str = "qcow2-internal.qcow2";

fn fixture() -> Vec<u8> {
    test_fixtures::vdisk(FIXTURE)
}

fn set_be16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
}

fn set_be32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn set_be64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_be_bytes());
}

fn field(bytes: &[u8], at: usize) -> usize {
    usize::try_from(be64(bytes, at)).unwrap()
}

/// Where the snapshot table and its entries are.
fn entries(bytes: &[u8]) -> Vec<usize> {
    let mut at = field(bytes, 64);
    let mut found = Vec::new();
    for _ in 0..be32(bytes, 60) {
        found.push(at);
        let id = usize::from(u16::from_be_bytes([bytes[at + 12], bytes[at + 13]]));
        let name = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
        let extra = usize::try_from(be32(bytes, at + 36)).unwrap();
        at = (at + 40 + extra + id + name).next_multiple_of(8);
    }
    found
}

fn disk(bytes: &[u8]) -> Disk {
    open(&mut Cursor::new(bytes), bytes.len() as u64, None).unwrap()
}

fn list(bytes: &[u8]) -> Result<Vec<InternalSnapshot>, DiskError> {
    disk(bytes).snapshots(&mut Cursor::new(bytes))
}

fn read_all(disk: &Disk, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    disk.reader(Cursor::new(bytes))
        .read_to_end(&mut out)
        .map_err(|error| error.to_string())?;
    Ok(out)
}

/// The bytes of snapshot `number` of the image `bytes`, or the error.
fn snapshot(bytes: &[u8], number: usize) -> Result<Vec<u8>, String> {
    let disk = disk(bytes);
    let snapshots = disk
        .snapshots(&mut Cursor::new(bytes))
        .map_err(|error| error.to_string())?;
    let opened = disk
        .snapshot(&snapshots[number], &mut Cursor::new(bytes))
        .map_err(|error| error.to_string())?;
    read_all(&opened, bytes)
}

fn refusal_message(result: Result<Vec<InternalSnapshot>, DiskError>) -> String {
    match result {
        Err(DiskError::Refused(refusal)) => refusal.message,
        Err(other) => panic!("not a refusal: {other}"),
        Ok(list) => panic!("listed {list:?}"),
    }
}

#[test]
fn the_snapshot_table_is_listed_and_each_snapshot_opens() {
    let bytes = fixture();
    let snapshots = list(&bytes).unwrap();
    let ids: Vec<&str> = snapshots.iter().map(|s| s.id.as_str()).collect();
    let names: Vec<&str> = snapshots.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(ids, ["1", "2", "3"]);
    assert_eq!(names, ["first", "second: a/b", "first"]);
    assert!(
        snapshots
            .iter()
            .all(|s| s.size == 4 << 20 && s.date.is_some())
    );
    let active = read_all(&disk(&bytes), &bytes).unwrap();
    let first = snapshot(&bytes, 0).unwrap();
    let second = snapshot(&bytes, 1).unwrap();
    assert_eq!(first.len(), 4 << 20);
    assert!(first != second && second != active && first != active);
    assert!(
        snapshot(&bytes, 2).unwrap() == second,
        "the same state twice"
    );
    // The MBR and the space before the partition are the same in all.
    assert!(first[..1 << 20] == active[..1 << 20]);
    // A snapshot not of this image is refused.
    let disk = disk(&bytes);
    let mut other = snapshots[0].clone();
    other.table.0 += 512;
    assert!(disk.snapshot(&other, &mut Cursor::new(&bytes)).is_err());
    // Snapshot disks are read-only and have no snapshots of their own.
    let opened = disk
        .snapshot(&snapshots[0], &mut Cursor::new(&bytes))
        .unwrap();
    assert!(matches!(
        opened.write_support(),
        WriteSupport::ReadOnly(reason) if reason == super::super::SNAPSHOT_WRITE_MESSAGE
    ));
    assert_eq!(opened.snapshots(&mut Cursor::new(&bytes)).unwrap(), []);
    // The preview notes them.
    let info = info(&mut Cursor::new(&bytes), bytes.len() as u64);
    assert!(info.notes.contains(&"Internal snapshots"));
}

/// QEMU does not write the padding of the last snapshot table entry: in
/// `qcow2-snapshot.qcow2` the image ends with the entry's name, before its
/// padding (a regression: such tables were refused as damaged).
#[test]
fn the_last_entry_may_end_with_the_image_before_its_padding() {
    let bytes = test_fixtures::vdisk("qcow2-snapshot.qcow2");
    let last = *entries(&bytes).last().unwrap();
    let id = usize::from(u16::from_be_bytes([bytes[last + 12], bytes[last + 13]]));
    let name = usize::from(u16::from_be_bytes([bytes[last + 14], bytes[last + 15]]));
    let extra = usize::try_from(be32(&bytes, last + 36)).unwrap();
    let end = last + 40 + extra + id + name;
    assert_eq!(bytes.len(), end, "the fixture ends with the name");
    assert_ne!(end % 8, 0);
    let snapshots = list(&bytes).unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].name, "before");
    assert!(snapshot(&bytes, 0).is_ok());
    // A name that runs past the end is still refused.
    let mut cut = bytes.clone();
    cut.truncate(end - 1);
    assert_eq!(refusal_message(list(&cut)), SNAPSHOT_TABLE_MESSAGE);
}

#[test]
fn images_without_snapshots_list_none() {
    let mut bytes = fixture();
    set_be32(&mut bytes, 60, 0);
    // The offset does not matter without snapshots.
    set_be64(&mut bytes, 64, u64::MAX);
    assert_eq!(list(&bytes).unwrap(), []);
}

/// Damaged snapshot tables refuse the snapshots (with the reason) and leave
/// the current state readable.
#[test]
fn damaged_snapshot_tables_are_refused() {
    let good = fixture();
    let active = read_all(&disk(&good), &good).unwrap();
    let table = field(&good, 64);
    let l1 = field(&good, 40);
    let len = good.len() as u64;
    let last = *entries(&good).last().unwrap();
    let cases: Vec<(&str, Edit, &str)> = vec![
        (
            "a huge count",
            Box::new(|b| set_be32(b, 60, u32::MAX)),
            SNAPSHOT_COUNT_MESSAGE,
        ),
        (
            "one over the limit",
            Box::new(|b| set_be32(b, 60, MAX_SNAPSHOTS + 1)),
            SNAPSHOT_COUNT_MESSAGE,
        ),
        (
            "the table past the end",
            Box::new(move |b| set_be64(b, 64, len.next_multiple_of(65536))),
            SNAPSHOT_TABLE_MESSAGE,
        ),
        (
            "the table at the end of the address space",
            Box::new(|b| set_be64(b, 64, u64::MAX)),
            SNAPSHOT_TABLE_MESSAGE,
        ),
        (
            "the table not aligned",
            Box::new(move |b| set_be64(b, 64, table as u64 + 8)),
            SNAPSHOT_TABLE_MESSAGE,
        ),
        (
            "the table over the header",
            Box::new(|b| set_be64(b, 64, 0)),
            SNAPSHOT_TABLE_MESSAGE,
        ),
        (
            "the table over the L1 table",
            Box::new(move |b| {
                // The L1 table's one entry and the zeros after it make one
                // entry of 40 bytes.
                set_be64(b, 64, l1 as u64);
                set_be32(b, 60, 1);
            }),
            SNAPSHOT_TABLE_MESSAGE,
        ),
        (
            "an entry past the end of the image",
            Box::new(move |b| {
                // A table in a new last cluster whose one entry's name runs
                // past the end of the image.
                let at = b.len();
                b.resize(at + 65536, 0);
                set_be16(b, at + 14, u16::MAX);
                set_be64(b, 64, at as u64);
                set_be32(b, 60, 1);
            }),
            SNAPSHOT_TABLE_MESSAGE,
        ),
        (
            "too much extra data",
            Box::new(move |b| set_be32(b, last + 36, 1025)),
            SNAPSHOT_TABLE_MESSAGE,
        ),
        (
            "huge extra data",
            Box::new(move |b| set_be32(b, last + 36, u32::MAX)),
            SNAPSHOT_TABLE_MESSAGE,
        ),
    ];
    for (what, edit, expected) in cases {
        let mut bytes = good.clone();
        edit(&mut bytes);
        assert_eq!(refusal_message(list(&bytes)), expected, "{what}");
        assert!(read_all(&disk(&bytes), &bytes).unwrap() == active, "{what}");
    }
    // More entries than the table holds: what follows is read as entries
    // until one is bad or the image ends, never a panic.
    let mut bytes = good.clone();
    set_be32(&mut bytes, 60, MAX_SNAPSHOTS);
    let _ = list(&bytes);
}

/// A snapshot whose L1 table is bad is refused when opened; the other
/// snapshots and the current state still read.
#[test]
fn bad_snapshot_l1_tables_are_refused() {
    let good = fixture();
    let first = entries(&good)[0];
    let l1 = be64(&good, 40);
    let table = be64(&good, 64);
    let len = good.len() as u64;
    let second = snapshot(&good, 1).unwrap();
    let cases: Vec<(&str, Edit)> = vec![
        (
            "not aligned",
            Box::new(move |b| set_be64(b, first, 0x80200)),
        ),
        ("over the header", Box::new(move |b| set_be64(b, first, 0))),
        (
            "past the end",
            Box::new(move |b| set_be64(b, first, len.next_multiple_of(65536))),
        ),
        (
            "at the end of the address space",
            Box::new(move |b| set_be64(b, first, OFFSET_MASK)),
        ),
        (
            "over the current L1 table",
            Box::new(move |b| set_be64(b, first, l1)),
        ),
        (
            "over the snapshot table",
            Box::new(move |b| set_be64(b, first, table)),
        ),
        (
            "more entries than the limit",
            Box::new(move |b| set_be32(b, first + 8, u32::MAX)),
        ),
        (
            "more entries than the image holds",
            Box::new(move |b| set_be32(b, first + 8, 1 << 20)),
        ),
        (
            "a disk too large for any L1 table",
            Box::new(move |b| set_be64(b, first + 40 + 8, u64::MAX)),
        ),
        (
            "an L2 table outside the image",
            Box::new(move |b| {
                let at = usize::try_from(be64(b, first)).unwrap();
                set_be64(b, at, len.next_multiple_of(65536) | COPIED);
            }),
        ),
        (
            "an L2 table over its own L1 table",
            Box::new(move |b| {
                let at = usize::try_from(be64(b, first)).unwrap();
                let own = be64(b, first);
                set_be64(b, at, own);
            }),
        ),
        (
            "reserved L1 bits",
            Box::new(move |b| {
                let at = usize::try_from(be64(b, first)).unwrap();
                let entry = be64(b, at);
                set_be64(b, at, entry | 1);
            }),
        ),
    ];
    for (what, edit) in cases {
        let mut bytes = good.clone();
        edit(&mut bytes);
        let snapshots = list(&bytes).unwrap_or_else(|error| panic!("{what}: {error}"));
        let disk = disk(&bytes);
        match disk.snapshot(&snapshots[0], &mut Cursor::new(&bytes)) {
            Err(DiskError::Refused(refusal)) => {
                assert_eq!(refusal.message, SNAPSHOT_L1_MESSAGE, "{what}");
                assert!(
                    refusal
                        .items
                        .iter()
                        .any(|item| item.name == "l1_table_offset"),
                    "{what}"
                );
            }
            Err(other) => panic!("{what}: not a refusal: {other}"),
            Ok(_) => panic!("{what}: opened"),
        }
        assert!(snapshot(&bytes, 1).unwrap() == second, "{what}");
    }
}

/// An L1 table shorter than the snapshot's disk needs leaves the rest
/// unallocated; a snapshot disk of another size has that size.
#[test]
fn short_l1_tables_and_other_sizes_read() {
    let good = fixture();
    let first = entries(&good)[0];
    let whole = snapshot(&good, 0).unwrap();
    // No L1 entries: the whole disk reads as zeros (no backing file).
    let mut bytes = good.clone();
    set_be32(&mut bytes, first + 8, 0);
    let empty = snapshot(&bytes, 0).unwrap();
    assert_eq!(empty.len(), whole.len());
    assert!(empty.iter().all(|byte| *byte == 0));
    // A smaller disk: the start of the same bytes.
    let mut bytes = good.clone();
    set_be64(&mut bytes, first + 40 + 8, 1 << 20);
    let small = snapshot(&bytes, 0).unwrap();
    assert!(small[..] == whole[..1 << 20]);
    // A larger one: zeros after the end of the L1 table's reach.
    let mut bytes = good.clone();
    set_be64(&mut bytes, first + 40 + 8, 1 << 40);
    let snapshots = list(&bytes).unwrap();
    assert_eq!(snapshots[0].size, 1 << 40);
    let disk = disk(&bytes);
    let opened = disk
        .snapshot(&snapshots[0], &mut Cursor::new(&bytes))
        .unwrap();
    let mut reader = opened.reader(Cursor::new(&bytes));
    let mut start = vec![0; 1 << 20];
    reader.read_exact(&mut start).unwrap();
    assert!(start[..] == whole[..1 << 20]);
    std::io::Seek::seek(&mut reader, std::io::SeekFrom::Start((1 << 40) - 4096)).unwrap();
    let mut end = vec![1; 4096];
    reader.read_exact(&mut end).unwrap();
    assert!(end.iter().all(|byte| *byte == 0));
}

/// IDs and names are read up to a limit and lossily: control characters
/// become replacement characters, long names are cut.
#[test]
fn long_and_odd_names_are_cut_and_made_text() {
    let mut bytes = fixture();
    let first = entries(&bytes)[0];
    let extra = usize::try_from(be32(&bytes, first + 36)).unwrap();
    // The ID `1` becomes a control character, the name `first` gets one.
    bytes[first + 40 + extra] = 7;
    bytes[first + 40 + extra + 2] = 0;
    let snapshots = list(&bytes).unwrap();
    assert_eq!(snapshots[0].id, "\u{FFFD}");
    assert_eq!(snapshots[0].name, "f\u{FFFD}rst");
    // A name of 65535 bytes (into the following entries and clusters) is
    // read up to the limit.
    let mut bytes = fixture();
    let last = *entries(&bytes).last().unwrap();
    set_be16(&mut bytes, last + 14, u16::MAX);
    let snapshots = list(&bytes).unwrap();
    assert!(snapshots[2].name.len() <= 3 * usize::try_from(SNAPSHOT_NAME_BYTES).unwrap());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random bytes in the snapshot table and the snapshots' L1 tables:
    /// listing and reading every snapshot ends with a result, never a panic,
    /// within the bounds of the other corruption tests.
    #[test]
    fn damaged_snapshot_tables_never_panic(
        edits in prop::collection::vec((0_usize..4, 0_usize..256, any::<u64>(), 1_usize..=8), 1..8),
    ) {
        let mut bytes = fixture();
        let table = field(&bytes, 64);
        let regions = [
            (table, 256),
            (field(&bytes, table), 64),
            (field(&bytes, table + 0x48), 64),
            (56, 16),
        ];
        for (region, offset, value, width) in edits {
            let (start, len) = regions[region];
            let at = start + offset % len;
            let value = value.to_be_bytes();
            for (index, byte) in value[8 - width..].iter().enumerate() {
                if let Some(slot) = bytes.get_mut(at + index) {
                    *slot = *byte;
                }
            }
        }
        let Ok(disk) = open(&mut Cursor::new(&bytes), bytes.len() as u64, None) else {
            return Ok(());
        };
        let Ok(snapshots) = disk.snapshots(&mut Cursor::new(&bytes)) else {
            return Ok(());
        };
        prop_assert!(snapshots.len() <= MAX_SNAPSHOTS as usize);
        for found in snapshots.iter().take(4) {
            if let Ok(opened) = disk.snapshot(found, &mut Cursor::new(&bytes)) {
                let mut reader = opened.reader(Cursor::new(&bytes));
                let mut buffer = vec![0; 64 << 10];
                let mut total = 0_u64;
                while total < 8 << 20 {
                    match reader.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => total += count as u64,
                    }
                }
            }
        }
    }
}

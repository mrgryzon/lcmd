//! Unit and corruption tests of the NTFS reader on synthetic structures (the
//! driver's tests in `ntfs_fs_tests.rs` use the fixture volume).
#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;

use proptest::prelude::*;

use super::list::MAX_ATTRIBUTES;
use super::runs::MAX_EXTENTS;
use super::*;
use crate::archive::vdisk::DiskError;

const GEOMETRY: Geometry = Geometry {
    cluster_size: 512,
    record_size: 1024,
};
/// Where the first attribute of a [`file_record`] starts.
const FIRST: usize = 0x38;

fn reason(error: DiskError) -> String {
    match error {
        DiskError::Invalid(reason) => reason.into_owned(),
        other => panic!("expected a reason, got {other:?}"),
    }
}

/// The data runs `runs` (clusters, first cluster or `None` for a hole)
/// encoded as mapping pairs.
fn encode_runs(runs: &[(u64, Option<u64>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last = 0_i64;
    for &(count, lcn) in runs {
        if let Some(lcn) = lcn {
            let delta = lcn.cast_signed() - last;
            last = lcn.cast_signed();
            out.push(0x44);
            out.extend_from_slice(&(count as u32).to_le_bytes());
            out.extend_from_slice(&(delta as i32).to_le_bytes());
        } else {
            out.push(0x04);
            out.extend_from_slice(&(count as u32).to_le_bytes());
        }
    }
    out.push(0);
    out
}

/// A resident attribute of type `kind` named `name` holding `value`.
fn resident(kind: u32, instance: u16, name: &str, value: &[u8]) -> Vec<u8> {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let value_at = (0x18 + name.len()).next_multiple_of(8);
    let mut attribute = vec![0; value_at];
    attribute[0..4].copy_from_slice(&kind.to_le_bytes());
    attribute[9] = (name.len() / 2) as u8;
    attribute[0x0A..0x0C].copy_from_slice(&0x18_u16.to_le_bytes());
    attribute[0x0E..0x10].copy_from_slice(&instance.to_le_bytes());
    attribute[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
    attribute[0x14..0x16].copy_from_slice(&(value_at as u16).to_le_bytes());
    attribute[0x18..0x18 + name.len()].copy_from_slice(&name);
    attribute.extend_from_slice(value);
    attribute.resize(attribute.len().next_multiple_of(8), 0);
    let length = attribute.len() as u32;
    attribute[4..8].copy_from_slice(&length.to_le_bytes());
    attribute
}

/// A non-resident attribute of type `kind` with a value of `size` bytes
/// (initialized up to `initialized`) in the data runs `runs`.
fn non_resident(kind: u32, instance: u16, size: u64, initialized: u64, runs: &[u8]) -> Vec<u8> {
    let mut attribute = vec![0; 0x40];
    attribute[0..4].copy_from_slice(&kind.to_le_bytes());
    attribute[8] = 1;
    attribute[0x0A..0x0C].copy_from_slice(&0x40_u16.to_le_bytes());
    attribute[0x0E..0x10].copy_from_slice(&instance.to_le_bytes());
    attribute[0x20..0x22].copy_from_slice(&0x40_u16.to_le_bytes());
    attribute[0x28..0x30].copy_from_slice(&size.next_multiple_of(512).to_le_bytes());
    attribute[0x30..0x38].copy_from_slice(&size.to_le_bytes());
    attribute[0x38..0x40].copy_from_slice(&initialized.to_le_bytes());
    attribute.extend_from_slice(runs);
    attribute.resize(attribute.len().next_multiple_of(8), 0);
    let length = attribute.len() as u32;
    attribute[4..8].copy_from_slice(&length.to_le_bytes());
    attribute
}

/// A file record of 1 KiB (flags `flags`, sequence number 9) holding
/// `attributes`, as stored: the update sequence (number 7) applied to both
/// sectors.
fn file_record(flags: u16, attributes: &[Vec<u8>]) -> Vec<u8> {
    let mut record = vec![0; 1024];
    record[0..4].copy_from_slice(b"FILE");
    record[4..6].copy_from_slice(&0x30_u16.to_le_bytes());
    record[6..8].copy_from_slice(&3_u16.to_le_bytes());
    record[0x10..0x12].copy_from_slice(&9_u16.to_le_bytes());
    record[0x14..0x16].copy_from_slice(&(FIRST as u16).to_le_bytes());
    record[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
    record[0x1C..0x20].copy_from_slice(&1024_u32.to_le_bytes());
    let mut at = FIRST;
    for attribute in attributes {
        record[at..at + attribute.len()].copy_from_slice(attribute);
        at += attribute.len();
    }
    assert!(at + 8 < 510, "the attributes fit in the first sector");
    record[at..at + 4].copy_from_slice(&END.to_le_bytes());
    record[0x18..0x1C].copy_from_slice(&((at + 8) as u32).to_le_bytes());
    // The last two bytes of each sector move to the array; the sectors end
    // in the number.
    record[0x30..0x32].copy_from_slice(&7_u16.to_le_bytes());
    for sector in 1..=2 {
        let end = sector * 512 - 2;
        let saved = 0x30 + 2 * sector;
        let bytes = [record[end], record[end + 1]];
        record[saved..saved + 2].copy_from_slice(&bytes);
        record[end..end + 2].copy_from_slice(&7_u16.to_le_bytes());
    }
    record
}

/// Where the attribute `index` of the record `raw` (made by [`file_record`])
/// starts.
fn attribute_at(raw: &[u8], index: usize) -> usize {
    let mut at = FIRST;
    for _ in 0..index {
        at += u32::from_le_bytes(raw[at + 4..at + 8].try_into().unwrap()) as usize;
    }
    at
}

/// A record with a standard information, a file name, a named stream and
/// non-resident data (two clusters at 10, then a hole).
fn sample_record() -> Vec<u8> {
    file_record(
        1,
        &[
            resident(STANDARD_INFORMATION, 0, "", &[0x11; 72]),
            resident(FILE_NAME, 1, "", &[0x22; 0x42 + 8]),
            resident(DATA, 2, "alt", b"stream"),
            non_resident(
                DATA,
                3,
                1500,
                1200,
                &encode_runs(&[(2, Some(10)), (1, None)]),
            ),
        ],
    )
}

#[test]
fn records_parse_with_their_update_sequence() {
    let record = FileRecord::parse(&sample_record(), 512, 1 << 20).unwrap();
    assert!(record.in_use());
    assert!(!record.is_directory());
    assert_eq!(record.sequence(), 9);
    assert_eq!(record.base_record(), 0);
    let kinds: Vec<u32> = record.attributes().map(|a| a.kind()).collect();
    assert_eq!(kinds, [STANDARD_INFORMATION, FILE_NAME, DATA, DATA]);
    let named = record.attributes().nth(2).unwrap();
    assert_eq!(named.named(), Ok(true));
    assert_eq!(named.resident_value().unwrap(), Ok(&b"stream"[..]));
    assert_eq!(named.lowest_vcn(), 0);
    let data = record.attributes().nth(3).unwrap();
    assert!(!data.is_resident());
    assert_eq!(data.named(), Ok(false));
    assert_eq!(data.instance(), 3);
    assert_eq!(data.value_length(), 1500);
    assert_eq!(data.initialized_size(), 1200);
    assert!(data.resident_value().is_none());
    assert_eq!(
        decode_runs(data.runs(), 512, 1 << 20),
        Ok(vec![(2, Some(10)), (1, None)])
    );
    assert_eq!(record.find(DATA).map(|a| a.instance()), Some(2));
    assert!(record.find(REPARSE_POINT).is_none());
    // A folder, not in use.
    let folder = FileRecord::parse(&file_record(2, &[]), 512, 1 << 20).unwrap();
    assert!(folder.is_directory());
    assert!(!folder.in_use());
}

#[test]
fn damaged_records_say_why() {
    let good = sample_record();
    let parse = |patch: &dyn Fn(&mut Vec<u8>)| {
        let mut raw = good.clone();
        patch(&mut raw);
        FileRecord::parse(&raw, 512, 1 << 20).map(drop)
    };
    assert!(parse(&|raw| raw[0] = b'B').unwrap_err().contains("invalid"));
    assert!(parse(&|raw| raw.truncate(1000)).is_err());
    assert!(parse(&|raw| raw[1022] ^= 1).unwrap_err().contains("torn"));
    assert!(
        parse(&|raw| raw[6] = 9)
            .unwrap_err()
            .contains("update sequence")
    );
    assert!(parse(&|raw| raw[4] = 0xFF).is_err());
    // Bytes in use past the bytes allocated, allocated past the record.
    assert!(parse(&|raw| raw[0x19] = 8).is_err());
    assert!(parse(&|raw| raw[0x1D] = 8).is_err());
    // An attribute too short for its header or past the record, a
    // non-resident standard information, runs past the attribute or the
    // volume.
    assert!(parse(&|raw| raw[FIRST + 4] = 16).is_err());
    assert!(parse(&|raw| raw[FIRST + 5] = 8).is_err());
    assert!(
        parse(&|raw| raw[FIRST + 8] = 1)
            .unwrap_err()
            .contains("not resident")
    );
    let data = attribute_at(&good, 3);
    assert!(parse(&|raw| raw[data + 0x20] = 0xF0).is_err());
    assert!(
        FileRecord::parse(&good, 512, 4096)
            .unwrap_err()
            .contains("outside")
    );
    // A damaged name or value is refused when it is read.
    let named = attribute_at(&good, 2);
    let mut raw = good.clone();
    raw[named + 0x0A] = 0xF0;
    raw[named + 0x10] = 0xF0;
    let record = FileRecord::parse(&raw, 512, 1 << 20).unwrap();
    let attribute = record.attributes().nth(2).unwrap();
    assert!(attribute.named().is_err());
    assert!(attribute.resident_value().unwrap().is_err());
    // Attributes past the bytes in use are not read.
    let mut short = good.clone();
    short[0x18..0x1C].copy_from_slice(&(FIRST as u32 + 4).to_le_bytes());
    let record = FileRecord::parse(&short, 512, 1 << 20).unwrap();
    assert_eq!(record.attributes().count(), 1);
}

#[test]
fn data_runs_decode_with_signed_offsets_and_holes() {
    // 4 clusters at 100, a hole of 2, 3 clusters at 40 (a negative offset).
    let runs = [0x11, 4, 100, 0x01, 2, 0x11, 3, 0xC4, 0];
    assert_eq!(
        decode_runs(&runs, 512, 1 << 20),
        Ok(vec![(4, Some(100)), (2, None), (3, Some(40))])
    );
    // Without the end marker: up to the end of the bytes.
    assert_eq!(decode_runs(&runs[..5], 512, 1 << 20).unwrap().len(), 2);
    // Fields wider than 8 bytes, cut short, before cluster 0, outside.
    assert!(decode_runs(&[0x09], 512, 1 << 20).is_err());
    assert!(decode_runs(&[0x21, 4], 512, 1 << 20).is_err());
    assert!(decode_runs(&[0x11, 1, 0xFF, 0], 512, 1 << 20).is_err());
    assert!(
        decode_runs(&[0x11, 4, 100], 512, 100 * 512)
            .unwrap_err()
            .contains("outside")
    );
    let mut huge = vec![0x88];
    huge.extend_from_slice(&i64::MAX.to_le_bytes());
    huge.extend_from_slice(&1_i64.to_le_bytes());
    assert!(decode_runs(&huge, 512, u64::MAX).is_err());
}

#[test]
fn extents_are_checked_and_contiguous() {
    let mut extents = Vec::new();
    append_extents(&mut extents, &[(2, Some(10)), (1, None)], 512, 1 << 20).unwrap();
    append_extents(&mut extents, &[(1, Some(3))], 512, 1 << 20).unwrap();
    let extent = |start, len, at| Extent { start, len, at };
    assert_eq!(
        extents,
        [
            extent(0, 1024, Some(5120)),
            extent(1024, 512, None),
            extent(1536, 512, Some(1536)),
        ]
    );
    let refused = |runs: &[(u64, Option<u64>)], len| {
        reason(append_extents(&mut Vec::new(), runs, 512, len).unwrap_err())
    };
    assert!(refused(&[(0, Some(1))], 1 << 20).contains("invalid"));
    assert!(refused(&[(4, Some(1))], 2048).contains("outside"));
    assert!(refused(&[(u64::MAX, None)], 1 << 20).contains("invalid"));
    assert!(refused(&[(1 << 54, None), (1 << 54, None)], 1 << 20).contains("invalid"));
    // At most `MAX_EXTENTS`.
    let mut full = vec![extent(0, 512, None); MAX_EXTENTS];
    assert!(
        reason(append_extents(&mut full, &[(1, None)], 512, 1 << 20).unwrap_err())
            .contains("too many")
    );
}

#[test]
fn attribute_lists_are_bounded() {
    let entry = |kind: u32, length: u16| {
        let mut entry = vec![0; usize::from(length)];
        entry[0..4].copy_from_slice(&kind.to_le_bytes());
        entry[4..6].copy_from_slice(&length.to_le_bytes());
        entry[6] = 1;
        entry[8..16].copy_from_slice(&7_u64.to_le_bytes());
        entry[16..24].copy_from_slice(&(0x2A_u64 | 3_u64 << 48).to_le_bytes());
        entry[24..26].copy_from_slice(&5_u16.to_le_bytes());
        entry
    };
    let mut list = entry(DATA, 32);
    list.extend(entry(FILE_NAME, 40));
    list.extend([0; 10]);
    let entries = list_entries(&list).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].kind, DATA);
    assert!(entries[0].named);
    assert_eq!(entries[0].lowest_vcn, 7);
    assert_eq!(entries[0].record, 42, "without the sequence number");
    assert_eq!(entries[0].instance, 5);
    assert_eq!(entries[1].kind, FILE_NAME);
    // An entry shorter than its header, or past the list.
    let mut short = entry(DATA, 32);
    short[4] = 20;
    assert!(list_entries(&short).is_err());
    let mut long = entry(DATA, 32);
    long[4] = 64;
    assert!(list_entries(&long).is_err());
    // At most `MAX_ATTRIBUTES` entries.
    let many: Vec<u8> = (0..=MAX_ATTRIBUTES).flat_map(|_| entry(DATA, 32)).collect();
    assert!(list_entries(&many).unwrap_err().contains("too many"));
}

/// A volume of 64 KiB whose cluster 10 holds `A`s and cluster 11 `B`s.
fn volume_bytes() -> Vec<u8> {
    let mut data = vec![0; 64 * 1024];
    data[10 * 512..11 * 512].fill(b'A');
    data[11 * 512..12 * 512].fill(b'B');
    data
}

#[test]
fn values_read_through_runs_with_holes() {
    let data = volume_bytes();
    let mut cursor = Cursor::new(&data[..]);
    let mut volume = Volume::new(&mut cursor, data.len() as u64, GEOMETRY);
    let raw = file_record(
        1,
        &[
            resident(REPARSE_POINT, 0, "", b"resident"),
            non_resident(
                DATA,
                1,
                1300,
                1300,
                &encode_runs(&[(1, Some(11)), (1, None), (1, Some(10))]),
            ),
            non_resident(DATA, 2, 2000, 2000, &encode_runs(&[(1, Some(10))])),
        ],
    );
    let record = FileRecord::parse(&raw, 512, data.len() as u64).unwrap();
    let attributes: Vec<Attribute<'_>> = record.attributes().collect();
    assert_eq!(
        volume.value(&attributes[0], 100).unwrap().unwrap(),
        b"resident"
    );
    assert_eq!(volume.value(&attributes[0], 4).unwrap(), None, "too long");
    let value = volume.value(&attributes[1], 4096).unwrap().unwrap();
    assert_eq!(value.len(), 1300);
    assert!(value[..512].iter().all(|&byte| byte == b'B'));
    assert!(value[512..1024].iter().all(|&byte| byte == 0));
    assert!(value[1024..].iter().all(|&byte| byte == b'A'));
    // Runs that end before the value.
    assert!(volume.value(&attributes[2], 4096).is_err());
    // Reads outside the volume are damaged structures, not panics.
    assert!(matches!(
        volume.bytes(data.len() as u64 - 10, 20),
        Err(DiskError::Invalid(_))
    ));
    assert!(matches!(
        volume.bytes(u64::MAX, 1),
        Err(DiskError::Invalid(_))
    ));
    assert!(volume.bytes(0, 2 << 20).is_err(), "too large");
    // A volume whose data ends early: an I/O error.
    let mut cut = Cursor::new(&data[..1000]);
    let mut volume = Volume::new(&mut cut, data.len() as u64, GEOMETRY);
    assert!(matches!(volume.bytes(0, 512), Err(DiskError::Io(_))));
}

/// A volume whose master file table (4 records at cluster 16) holds `records`
/// after record 0.
fn mft_volume(records: &[Vec<u8>]) -> Vec<u8> {
    let mut data = volume_bytes();
    let zero = file_record(
        1,
        &[non_resident(
            DATA,
            0,
            4096,
            4096,
            &encode_runs(&[(8, Some(16))]),
        )],
    );
    data[16 * 512..16 * 512 + 1024].copy_from_slice(&zero);
    for (index, record) in records.iter().enumerate() {
        let at = 16 * 512 + (index + 1) * 1024;
        data[at..at + 1024].copy_from_slice(record);
    }
    data
}

#[test]
fn master_file_tables_map_their_records() {
    let data = mft_volume(&[sample_record()]);
    let mut cursor = Cursor::new(&data[..]);
    let mut volume = Volume::new(&mut cursor, data.len() as u64, GEOMETRY);
    let mft = MftMap::read(&mut volume, 16 * 512).unwrap();
    assert_eq!(mft.records(GEOMETRY), 4);
    let record = mft.record(&mut volume, 1).unwrap();
    assert_eq!(record.sequence(), 9);
    let data_attribute = record.attributes().nth(3).unwrap();
    let value = volume.value(&data_attribute, 4096).unwrap().unwrap();
    assert_eq!(value.len(), 1500);
    // A never written record, and numbers past the table.
    assert!(mft.record(&mut volume, 2).is_err());
    for number in [4, 1 << 40, u64::MAX] {
        assert!(
            reason(mft.record(&mut volume, number).unwrap_err()).contains("number"),
            "{number}"
        );
    }
    // A table without data, or with resident data.
    let open = |zero: Vec<u8>| {
        let mut data = data.clone();
        data[16 * 512..16 * 512 + 1024].copy_from_slice(&zero);
        let mut cursor = Cursor::new(&data[..]);
        let mut volume = Volume::new(&mut cursor, data.len() as u64, GEOMETRY);
        MftMap::read(&mut volume, 16 * 512).map(drop)
    };
    assert!(reason(open(file_record(1, &[])).unwrap_err()).contains("no data"));
    let resident_data = file_record(1, &[resident(DATA, 0, "", b"x")]);
    assert!(reason(open(resident_data).unwrap_err()).contains("invalid"));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// Any bytes as data runs: no panic, at most one run per byte, every run
    /// with clusters inside the volume, and extents that follow each other.
    #[test]
    fn any_data_runs_are_bounded(
        runs in prop::collection::vec(any::<u8>(), 0..64),
        len in 1_u64..(1 << 40),
    ) {
        if let Ok(decoded) = decode_runs(&runs, 4096, len) {
            prop_assert!(decoded.len() <= runs.len());
            for &(count, lcn) in &decoded {
                if let Some(lcn) = lcn {
                    prop_assert!((lcn + count) * 4096 <= len);
                }
            }
            let mut extents = Vec::new();
            if append_extents(&mut extents, &decoded, 4096, len).is_ok() {
                let mut next = 0;
                for extent in &extents {
                    prop_assert_eq!(extent.start, next);
                    next = extent.start + extent.len;
                    prop_assert!(extent.at.is_none_or(|at| at + extent.len <= len));
                }
                let end = |extents: &[Extent]| extents.last().map(|e| e.start + e.len);
                prop_assert_eq!(end(&zero_past(extents.clone(), next / 2)), end(&extents));
            }
        }
    }

    /// Any bytes as an attribute list: no panic, at most one entry per
    /// entry header's worth of bytes.
    #[test]
    fn any_attribute_lists_are_bounded(list in prop::collection::vec(any::<u8>(), 0..512)) {
        if let Ok(entries) = list_entries(&list) {
            prop_assert!(entries.len() <= list.len() / 26);
        }
    }

    /// Random byte flips in a file record (and records cut short) never
    /// panic, and what a damaged record that still parses holds reads
    /// without a panic.
    #[test]
    fn damaged_records_never_panic(
        flips in prop::collection::vec((0_usize..1024, any::<u8>()), 1..16),
        cut in prop::option::of(0_usize..1024),
    ) {
        let mut raw = sample_record();
        for (at, value) in flips {
            raw[at] ^= value | 1;
        }
        if let Some(cut) = cut {
            raw.truncate(cut);
        }
        if let Ok(record) = FileRecord::parse(&raw, 512, 1 << 20) {
            let _ = (record.in_use(), record.is_directory(), record.sequence(), record.base_record());
            for attribute in record.attributes() {
                let _ = (attribute.kind(), attribute.flags(), attribute.instance());
                let _ = (attribute.named(), attribute.value_length(), attribute.lowest_vcn());
                let _ = (attribute.initialized_size(), attribute.resident_value());
                prop_assert!(decode_runs(attribute.runs(), 512, 1 << 20).is_ok());
            }
        }
    }

    /// Random byte flips in a small master file table never panic: mapping
    /// it, reading each record and each attribute value.
    #[test]
    fn damaged_master_file_tables_never_panic(
        flips in prop::collection::vec((0_usize..2048, any::<u8>()), 1..16),
    ) {
        let mut data = mft_volume(&[sample_record()]);
        for (at, value) in flips {
            data[16 * 512 + at] ^= value | 1;
        }
        let mut cursor = Cursor::new(&data[..]);
        let mut volume = Volume::new(&mut cursor, data.len() as u64, GEOMETRY);
        if let Ok(mft) = MftMap::read(&mut volume, 16 * 512) {
            for number in 0..mft.records(GEOMETRY).min(16) {
                if let Ok(record) = mft.record(&mut volume, number) {
                    for attribute in record.attributes() {
                        let _ = volume.value(&attribute, 64 * 1024);
                    }
                }
            }
        }
    }
}

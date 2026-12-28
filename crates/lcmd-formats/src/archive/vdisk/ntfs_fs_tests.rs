#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;
use std::time::Instant;

use proptest::prelude::*;

use super::*;
use crate::archive::fat::Region;
use crate::archive::vdisk::ntfs::{check_record, decode_runs, lznt1_compress};
use crate::archive::vdisk::test_fixtures as fixtures;
use crate::archive::vdisk::{FileSystem, identify};

const MIB: usize = 1 << 20;
/// The time of every entry of the fixture (2024-01-02 03:04:06 UTC).
const STAMP: u64 = 1_704_164_646;

/// The NTFS volume of the `ntfs-mbr.img` fixture (2 MiB at 1 MiB).
fn volume() -> Vec<u8> {
    fixtures::vdisk("ntfs-mbr.img")[MIB..3 * MIB].to_vec()
}

pub(super) fn limits() -> ScanLimits {
    ScanLimits {
        max_entries: 1000,
        max_depth: 32,
    }
}

/// Opens `data` as a volume of `len` bytes (shorter data: reads past it fail).
pub(super) fn open_as(data: &[u8], len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
    NtfsDriver.open(&mut Cursor::new(data), len)
}

pub(super) fn open(volume: &[u8]) -> Result<Arc<dyn VolumeFs>, DiskError> {
    open_as(volume, volume.len() as u64)
}

pub(super) fn scan_with(
    fs: &dyn VolumeFs,
    volume: &[u8],
    limits: ScanLimits,
) -> Result<(Vec<VolumeEntry>, ScanSummary), DiskError> {
    let mut entries = Vec::new();
    let summary = fs.scan(
        &mut Cursor::new(volume),
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )?;
    Ok((entries, summary))
}

pub(super) fn scan(fs: &dyn VolumeFs, volume: &[u8]) -> Vec<VolumeEntry> {
    scan_with(fs, volume, limits()).unwrap().0
}

pub(super) fn read(fs: &dyn VolumeFs, volume: &[u8], entry: &VolumeEntry) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    fs.open_file(
        Box::new(Cursor::new(volume.to_vec())),
        entry.file,
        entry.size,
    )?
    .read_to_end(&mut data)?;
    Ok(data)
}

pub(super) fn find<'a>(entries: &'a [VolumeEntry], path: &str) -> &'a VolumeEntry {
    entries
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| panic!("{path} is missing"))
}

pub(super) fn reason(error: DiskError) -> String {
    match error {
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => reason.into_owned(),
        other => panic!("expected a reason, got {other:?}"),
    }
}

/// The offset of the master file table of the fixture volume (contiguous).
pub(super) fn mft(volume: &[u8]) -> usize {
    le64(volume, 0x30) as usize * 512
}

/// The offset of the first attribute of type `kind` of the record at
/// `record`, if any (the attributes of the fixture lie in the first sector of
/// their record: no update sequence to apply).
fn find_attribute(volume: &[u8], record: usize, kind: u32) -> Option<usize> {
    let mut at = record + usize::from(le16(volume, record + 0x14));
    while at + 8 < record + 1024 {
        let found = le32(volume, at);
        let length = le32(volume, at + 4) as usize;
        if found == 0xFFFF_FFFF || length == 0 {
            return None;
        }
        if found == kind {
            return Some(at);
        }
        at += length;
    }
    None
}

fn attribute_of(volume: &[u8], record: usize, kind: u32) -> usize {
    find_attribute(volume, record, kind).unwrap_or_else(|| panic!("no attribute {kind:#x}"))
}

/// The offset of the file record whose file name is `name`.
pub(super) fn record_of(volume: &[u8], name: &str) -> usize {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    (mft(volume)..volume.len() - 1024)
        .step_by(1024)
        .find(|&at| {
            volume[at..at + 4] == *b"FILE"
                && find_attribute(volume, at, 0x30).is_some_and(|attribute| {
                    let length = le32(volume, attribute + 4) as usize;
                    volume[attribute..attribute + length]
                        .windows(name.len())
                        .any(|window| window == name.as_slice())
                })
        })
        .expect("no record has the name")
}

fn numbers() -> Vec<u8> {
    (1..=1200)
        .flat_map(|n| {
            format!("{n:05} ....................................................\n").into_bytes()
        })
        .collect()
}

/// The data of `Fragments/a.bin` (0) or `b.bin` (1).
fn fragments(which: usize) -> Vec<u8> {
    (0..400)
        .flat_map(|piece| {
            let line = format!("{} {piece:03} ", ["a", "b"][which]);
            let line = format!("{line}{}\n", ".".repeat(63 - line.len()));
            line.repeat(8).into_bytes()
        })
        .collect()
}

#[test]
fn ntfs_volumes_are_identified() {
    let volume = volume();
    let len = volume.len() as u64;
    assert_eq!(
        identify(&mut Cursor::new(volume), Region::whole(len)).unwrap(),
        FileSystem::Readable {
            driver: &NtfsDriver,
            name: "NTFS"
        }
    );
}

#[test]
fn scans_list_names_attributes_and_links() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let (entries, summary) = scan_with(fs.as_ref(), &volume, limits()).unwrap();
    assert_eq!(summary.label.as_deref(), Some("LCMD"));
    let mut paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    paths.sort_unstable();
    // No system files, no DOS name (LONGFI~1.TXT).
    let links: Vec<String> = (1..=40).map(|n| format!("Links/link {n:02}.txt")).collect();
    let mut expected = vec![
        "Docs",
        "Docs/Nested",
        "Docs/Nested/deep.txt",
        "Docs/numbers.txt",
        "Docs/readme link.txt",
        "Junction",
        "Long file name.txt",
        "Packed",
        "Packed/holes.bin",
        "Packed/mixed.bin",
        "Packed/noise.bin",
        "Packed/one.txt",
        "Packed/packed.txt",
        "Packed/text.txt",
        "Packed/two.txt",
        "System Volume Information",
        "Zażółć gęślą jaźń.txt",
        "empty.txt",
        "hidden.txt",
        "link to numbers",
        "readme.txt",
        "readonly.txt",
        "sparse.bin",
        "Fragments",
        "Fragments/a.bin",
        "Fragments/b.bin",
        "Links",
        "Links/target.txt",
    ];
    expected.extend(links.iter().map(String::as_str));
    expected.sort_unstable();
    assert_eq!(paths, expected);
    // Parents before their children.
    let mut seen = HashSet::new();
    for entry in &entries {
        if let Some((parent, _)) = entry.path.rsplit_once('/') {
            assert!(seen.contains(parent), "{} before its folder", entry.path);
        }
        seen.insert(entry.path.clone());
    }
    let readme = find(&entries, "readme.txt");
    assert_eq!(readme.kind, VolumeEntryKind::File);
    assert_eq!(readme.size, 19);
    assert_eq!(
        readme.modified,
        Some(UNIX_EPOCH + Duration::from_secs(STAMP))
    );
    // A hard link: the same file under another name.
    assert_eq!(find(&entries, "Docs/readme link.txt").file, readme.file);
    let target = find(&entries, "Links/target.txt").file;
    assert!(links.iter().all(|link| find(&entries, link).file == target));
    assert_eq!(find(&entries, "sparse.bin").size, MIB as u64);
    assert_eq!(find(&entries, "Packed/packed.txt").size, 32000);
    let attributes = |path: &str| find(&entries, path).attributes.unwrap();
    assert_eq!(attributes("hidden.txt") & 0x22, 0x22);
    assert_eq!(attributes("readonly.txt") & 0x1, 0x1);
    assert_eq!(attributes("Docs") & 0x10, 0x10);
    assert_eq!(attributes("Packed/packed.txt") & 0x800, 0x800);
    assert_eq!(attributes("sparse.bin") & 0x200, 0x200);
    assert!(find(&entries, "Docs").is_dir());
    assert!(find(&entries, "System Volume Information").is_dir());
    assert_eq!(
        find(&entries, "link to numbers").kind,
        VolumeEntryKind::Symlink("Docs/numbers.txt".into())
    );
    assert_eq!(
        find(&entries, "Junction").kind,
        VolumeEntryKind::Symlink("C:\\Windows".into())
    );
    assert_eq!(attributes("Junction") & 0x410, 0x410);
}

#[test]
fn files_read_back() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let text = |path: &str| read(fs.as_ref(), &volume, find(&entries, path)).unwrap();
    assert_eq!(text("readme.txt"), b"hello from ntfs-3g\n");
    assert_eq!(text("Docs/readme link.txt"), b"hello from ntfs-3g\n");
    assert_eq!(text("Docs/Nested/deep.txt"), b"deep\n");
    assert_eq!(text("Zażółć gęślą jaźń.txt"), "zażółć\n".as_bytes());
    assert_eq!(text("empty.txt"), b"");
    assert_eq!(text("Docs/numbers.txt"), numbers());
    // Data runs in extension records, listed by an attribute list.
    for (index, name) in ["a.bin", "b.bin"].iter().enumerate() {
        assert_eq!(text(&format!("Fragments/{name}")), fragments(index));
    }
    // Names in extension records.
    assert_eq!(text("Links/link 40.txt"), b"one file, many names\n");
    let sparse = text("sparse.bin");
    assert_eq!(sparse.len(), MIB);
    assert!(sparse[..MIB - 4].iter().all(|&byte| byte == 0));
    assert_eq!(&sparse[MIB - 4..], b"tail");
    // Read in small pieces.
    let entry = find(&entries, "Docs/numbers.txt");
    let mut reader = fs
        .open_file(
            Box::new(Cursor::new(volume.clone())),
            entry.file,
            entry.size,
        )
        .unwrap();
    let mut pieces = Vec::new();
    let mut buffer = [0; 333];
    loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        pieces.extend_from_slice(&buffer[..count]);
    }
    assert_eq!(pieces, numbers());
}

#[test]
fn unreadable_files_say_why() {
    let volume = volume();
    // EFS: the encrypted flag on resident data, which Windows never writes
    // (ntfs_efs_tests.rs reads real encrypted files).
    let mut encrypted = volume.clone();
    let data = attribute_of(&encrypted, record_of(&encrypted, "readme.txt"), 0x80);
    encrypted[data + 13] |= 0x40;
    let fs = open(&encrypted).unwrap();
    let entries = scan(fs.as_ref(), &encrypted);
    let error = read(fs.as_ref(), &encrypted, find(&entries, "readme.txt")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("invalid data"), "{error}");
    // A reference that no scan made fails cleanly.
    let unknown = VolumeEntry::file(
        "x".into(),
        10,
        FileRef {
            offset: 1 << 40,
            aux: 0,
        },
    );
    assert!(read(fs.as_ref(), &encrypted, &unknown).is_err());
}

#[test]
fn dirty_volumes_open() {
    let mut volume = volume();
    // The dirty flag of $VOLUME_INFORMATION (record 3).
    let info = attribute_of(&volume, mft(&volume) + 3 * 1024, 0x70);
    let value = info + usize::from(le16(&volume, info + 20));
    volume[value + 10] |= 1;
    let fs = open(&volume).unwrap();
    assert!(
        scan(fs.as_ref(), &volume)
            .iter()
            .any(|entry| entry.path == "readme.txt")
    );
}

#[test]
fn scans_honour_limits_and_cancel() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let shallow = ScanLimits {
        max_entries: 1000,
        max_depth: 1,
    };
    assert!(
        reason(scan_with(fs.as_ref(), &volume, shallow).unwrap_err()).contains("nested too deeply")
    );
    let few = ScanLimits {
        max_entries: 2,
        max_depth: 32,
    };
    assert!(reason(scan_with(fs.as_ref(), &volume, few).unwrap_err()).contains("limit"));
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        fs.scan(
            &mut Cursor::new(&volume),
            limits(),
            &cancel,
            &mut |_| Ok(())
        ),
        Err(DiskError::Cancelled)
    ));
    // An error of the visitor stops the scan.
    let mut count = 0;
    let stopped = fs.scan(
        &mut Cursor::new(&volume),
        limits(),
        &CancelToken::default(),
        &mut |_| {
            count += 1;
            Err(invalid("stop"))
        },
    );
    assert_eq!(count, 1);
    assert!(stopped.is_err());
}

#[test]
fn boot_sectors_that_do_not_fit_are_refused() {
    let volume = volume();
    let len = volume.len() as u64;
    let boot = &volume[..512];
    assert_eq!(
        check_boot_sector(boot, len).unwrap(),
        Geometry {
            cluster_size: 512,
            record_size: 1024
        }
    );
    let check = |at: usize, bytes: &[u8], len: u64| {
        let mut boot = boot.to_vec();
        boot[at..at + bytes.len()].copy_from_slice(bytes);
        reason(check_boot_sector(&boot, len).unwrap_err())
    };
    assert!(check(0, &[], len - 1024).contains("larger than its volume"));
    assert!(check(0x0B, &[0, 3], len).contains("sector size"));
    assert!(check(0x0D, &[3], len).contains("cluster size"));
    assert!(check(0x0D, &[0xF0], len).contains("cluster size"));
    // 127 clusters of 512 bytes (the field allows 127 clusters of 2 MiB:
    // 254 MiB per record).
    assert!(check(0x40, &[127], len).contains("record size"));
    assert!(check(0x40, &[0xF0], len).contains("record size"));
    assert!(check(0x30, &[0; 8], len).contains("master file table"));
    assert!(check(0x30, &[0xFF; 8], len).contains("master file table"));
    assert!(check(510, &[0, 0], len).contains("signature"));
    assert!(check(3, b"EXFAT   ", len).contains("missing"));
    // Opening says why.
    let mut damaged = volume.clone();
    damaged[0x40] = 127;
    assert!(reason(open(&damaged).unwrap_err()).contains("record size"));
}

#[test]
fn damaged_records_are_refused() {
    let volume = volume();
    let len = volume.len() as u64;
    let at = record_of(&volume, "numbers.txt");
    let good = volume[at..at + 1024].to_vec();
    assert_eq!(check_record(&good, 512, len), Ok(()));
    let patched = |offset: usize, bytes: &[u8]| {
        let mut record = good.clone();
        record[offset..offset + bytes.len()].copy_from_slice(bytes);
        check_record(&record, 512, len)
    };
    // Update sequence array past the record (also a u16 overflow at
    // 0xFFFE), none, and a torn sector.
    assert!(patched(4, &[0xFE, 0xFF]).is_err());
    assert!(patched(6, &[0, 0]).is_err());
    assert!(patched(510, &[0xAA, 0xBB]).unwrap_err().contains("torn"));
    // An attribute shorter than its header, or past the record.
    let first = usize::from(le16(&good, 0x14));
    assert!(patched(first + 4, &16_u32.to_le_bytes()).is_err());
    assert!(patched(first + 4, &4096_u32.to_le_bytes()).is_err());
    // A data run outside the volume: its cluster offset made huge.
    let data = attribute_of(&volume, at, 0x80) - at;
    let runs = data + usize::from(le16(&good, data + 32));
    let header = good[runs];
    let offset_at = runs + 1 + usize::from(header & 0x0F);
    let offset_len = usize::from(header >> 4);
    let mut far = vec![0; offset_len];
    far[offset_len - 1] = 0x7F;
    assert!(patched(offset_at, &far).unwrap_err().contains("outside"));
    // And the scan leaves that file out instead of reading it.
    let mut damaged = volume.clone();
    damaged[at + offset_at..at + offset_at + offset_len].copy_from_slice(&far);
    let fs = open(&damaged).unwrap();
    let entries = scan(fs.as_ref(), &damaged);
    assert!(entries.iter().all(|entry| entry.path != "Docs/numbers.txt"));
    assert!(
        entries
            .iter()
            .any(|entry| entry.path == "Docs/Nested/deep.txt")
    );
}

#[test]
fn times_convert_from_1601() {
    assert_eq!(time(0), None);
    assert_eq!(time(NT_EPOCH), Some(UNIX_EPOCH));
    assert_eq!(
        time(NT_EPOCH + 15),
        Some(UNIX_EPOCH + Duration::from_nanos(1500))
    );
    assert_eq!(
        time(NT_EPOCH - 10_000_000),
        UNIX_EPOCH.checked_sub(Duration::from_secs(1))
    );
    // Far in the future: a time where the platform can hold it, never a panic.
    let _ = time(u64::MAX);
}

/// Volumes cut short (reads past the data fail) are refused or fail with an
/// I/O error, never a panic (the `ntfs` crate used before panicked when the
/// read of its boot sector failed).
#[test]
fn volumes_cut_short_fail_cleanly() {
    let volume = volume();
    let len = volume.len() as u64;
    for keep in [0, 100, 600, 4096, 20_000] {
        assert!(open_as(&volume[..keep], len).is_err(), "{keep}");
    }
    // Cut inside the master file table (after its first 64 KiB, read at
    // once): opens (its log, past the cut, is ignored with a note), the scan
    // fails (I/O).
    let cut = &volume[..96 * 1024];
    let fs = open_as(cut, len).unwrap();
    let notes = NtfsDriver.notes(&mut Cursor::new(cut), len);
    assert!(
        notes.len() == 1 && notes[0].contains("could not be replayed"),
        "{notes:?}"
    );
    assert!(matches!(
        fs.scan(
            &mut Cursor::new(cut),
            limits(),
            &CancelToken::default(),
            &mut |_| Ok(())
        ),
        Err(DiskError::Io(_))
    ));
}

#[test]
fn bare_volumes_open_as_raw_disk_images() {
    use crate::archive::vdisk::{ContainerKind, DiskImage, HEAD_BYTES, probe};
    let volume = volume();
    let len = volume.len() as u64;
    assert!(NtfsDriver.bare_volume(&volume[..HEAD_BYTES], len));
    assert_eq!(
        probe(&volume[..HEAD_BYTES], &[], len),
        Some(ContainerKind::RAW)
    );
    let (image, mut reader) =
        DiskImage::open(Cursor::new(&volume[..]), len, ContainerKind::RAW).unwrap();
    assert_eq!(image.scheme, None);
    assert_eq!(image.volumes.len(), 1);
    assert_eq!(image.volumes[0].folder, "");
    assert_eq!(image.volumes[0].file_system.name(), Some("NTFS"));
    let fs = image.volumes[0].open_fs(&mut reader).unwrap().unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let readme = read(fs.as_ref(), &volume, find(&entries, "readme.txt")).unwrap();
    assert_eq!(readme, b"hello from ntfs-3g\n");
    // Not a bare NTFS volume: cut short, without the jump, a damaged boot
    // sector, another OEM id.
    assert!(!NtfsDriver.bare_volume(&volume[..HEAD_BYTES], len / 2));
    assert!(!NtfsDriver.bare_volume(&volume[..256], len));
    let damaged = |at: usize, value: u8| {
        let mut head = volume[..HEAD_BYTES].to_vec();
        head[at] = value;
        NtfsDriver.bare_volume(&head, len)
    };
    assert!(!damaged(0, 0));
    assert!(!damaged(0x0B, 3));
    assert!(!damaged(0x40, 0x7F));
    assert!(!damaged(3, b'X'));
    assert!(!damaged(510, 0));
}

#[test]
fn data_past_the_initialized_size_reads_as_zeros() {
    let mut volume = volume();
    let record = record_of(&volume, "numbers.txt");
    let data = attribute_of(&volume, record, 0x80);
    assert_ne!(volume[data + 8], 0, "non-resident");
    assert_eq!(le64(&volume, data + 0x38), numbers().len() as u64);
    volume[data + 0x38..data + 0x40].copy_from_slice(&1000_u64.to_le_bytes());
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let entry = find(&entries, "Docs/numbers.txt");
    assert_eq!(entry.size, numbers().len() as u64);
    let read = read(fs.as_ref(), &volume, entry).unwrap();
    assert_eq!(read.len(), numbers().len());
    assert_eq!(read[..1000], numbers()[..1000]);
    assert!(read[1000..].iter().all(|&byte| byte == 0));
    // An initialized size past the data size is bounded by it.
    volume[data + 0x38..data + 0x40].copy_from_slice(&u64::MAX.to_le_bytes());
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let read = super::tests::read(fs.as_ref(), &volume, find(&entries, "Docs/numbers.txt"));
    assert_eq!(read.unwrap(), numbers());
}

#[test]
fn extents_past_the_initialized_size_become_holes() {
    let extent = |start, len, at| Extent { start, len, at };
    let extents = vec![
        extent(0, 100, Some(1000)),
        extent(100, 100, None),
        extent(200, 100, Some(5000)),
        extent(300, 100, Some(9000)),
    ];
    assert_eq!(zero_past(extents.clone(), 400), extents);
    assert_eq!(
        zero_past(extents.clone(), 250),
        [
            extent(0, 100, Some(1000)),
            extent(100, 100, None),
            extent(200, 50, Some(5000)),
            extent(250, 50, None),
            extent(300, 100, None),
        ]
    );
    assert_eq!(
        zero_past(extents, 0),
        [
            extent(0, 100, None),
            extent(100, 100, None),
            extent(200, 100, None),
            extent(300, 100, None),
        ]
    );
}

/// The data runs `runs` (clusters, first cluster) encoded as mapping pairs.
fn encode_runs(runs: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last = 0_i64;
    for &(count, lcn) in runs {
        let delta = lcn.cast_signed() - last;
        last = lcn.cast_signed();
        out.push(0x44);
        out.extend_from_slice(&(count as u32).to_le_bytes());
        out.extend_from_slice(&(delta as i32).to_le_bytes());
    }
    out.push(0);
    out
}

/// A non-resident unnamed `$DATA` attribute (instance `instance`) of the
/// clusters `lowest..=highest` with the sizes `sizes` and the runs `runs`.
fn data_attribute(
    instance: u16,
    lowest: u64,
    highest: u64,
    sizes: [u64; 3],
    runs: &[u8],
) -> Vec<u8> {
    let mut attribute = vec![0; 0x40];
    attribute[0..4].copy_from_slice(&0x80_u32.to_le_bytes());
    attribute[8] = 1;
    attribute[0x0A..0x0C].copy_from_slice(&0x40_u16.to_le_bytes());
    attribute[0x0E..0x10].copy_from_slice(&instance.to_le_bytes());
    attribute[0x10..0x18].copy_from_slice(&lowest.to_le_bytes());
    attribute[0x18..0x20].copy_from_slice(&highest.to_le_bytes());
    attribute[0x20..0x22].copy_from_slice(&0x40_u16.to_le_bytes());
    for (index, size) in sizes.iter().enumerate() {
        let at = 0x28 + 8 * index;
        attribute[at..at + 8].copy_from_slice(&size.to_le_bytes());
    }
    attribute.extend_from_slice(runs);
    attribute.resize(attribute.len().next_multiple_of(8), 0);
    let length = attribute.len() as u32;
    attribute[4..8].copy_from_slice(&length.to_le_bytes());
    attribute
}

/// A resident `$ATTRIBUTE_LIST` naming `$DATA` pieces: (lowest cluster,
/// record, instance).
fn list_attribute(entries: &[(u64, u64, u16)]) -> Vec<u8> {
    let mut value = Vec::new();
    for &(lowest, record, instance) in entries {
        let mut entry = vec![0; 32];
        entry[0..4].copy_from_slice(&0x80_u32.to_le_bytes());
        entry[4..6].copy_from_slice(&32_u16.to_le_bytes());
        entry[7] = 0x1A;
        entry[8..16].copy_from_slice(&lowest.to_le_bytes());
        entry[16..24].copy_from_slice(&(record | 1 << 48).to_le_bytes());
        entry[24..26].copy_from_slice(&instance.to_le_bytes());
        value.extend(entry);
    }
    let mut attribute = vec![0; 0x18];
    attribute[0..4].copy_from_slice(&0x20_u32.to_le_bytes());
    attribute[4..8].copy_from_slice(&((0x18 + value.len()) as u32).to_le_bytes());
    attribute[0x0E..0x10].copy_from_slice(&2_u16.to_le_bytes());
    attribute[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
    attribute[0x14..0x16].copy_from_slice(&0x18_u16.to_le_bytes());
    attribute.extend(value);
    attribute
}

/// A file record of 1 KiB (in use, base record `base`) holding `attributes`,
/// as stored (update sequence number 1).
fn file_record(base: u64, attributes: &[Vec<u8>]) -> Vec<u8> {
    let mut record = vec![0; 1024];
    record[0..4].copy_from_slice(b"FILE");
    record[4..6].copy_from_slice(&0x30_u16.to_le_bytes());
    record[6..8].copy_from_slice(&3_u16.to_le_bytes());
    record[0x10..0x12].copy_from_slice(&1_u16.to_le_bytes());
    record[0x14..0x16].copy_from_slice(&0x38_u16.to_le_bytes());
    record[0x16..0x18].copy_from_slice(&1_u16.to_le_bytes());
    record[0x1C..0x20].copy_from_slice(&1024_u32.to_le_bytes());
    record[0x20..0x28].copy_from_slice(&base.to_le_bytes());
    let mut at = 0x38;
    for attribute in attributes {
        record[at..at + attribute.len()].copy_from_slice(attribute);
        at += attribute.len();
    }
    assert!(at + 8 < 510, "the attributes fit in the first sector");
    record[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    record[0x18..0x1C].copy_from_slice(&((at + 8) as u32).to_le_bytes());
    record[0x30..0x32].copy_from_slice(&1_u16.to_le_bytes());
    record[510..512].copy_from_slice(&1_u16.to_le_bytes());
    record[1022..1024].copy_from_slice(&1_u16.to_le_bytes());
    record
}

/// The fixture volume with the data runs of its master file table split:
/// record 0 maps the clusters before `split` and names, in an attribute list,
/// the record `holder` (rewritten as an extension record of record 0) for the
/// rest, which it holds from the cluster `from`.
fn split_mft(split: u64, holder: u64, from: u64) -> Vec<u8> {
    let mut volume = volume();
    let mft = mft(&volume);
    let data = attribute_of(&volume, mft, 0x80);
    let runs_at = data + usize::from(le16(&volume, data + 0x20));
    let length = le32(&volume, data + 4) as usize;
    let runs = decode_runs(&volume[runs_at..data + length], 512, volume.len() as u64).unwrap();
    let sizes = [0x28, 0x30, 0x38].map(|at| le64(&volume, data + at));
    // Cluster by cluster.
    let clusters: Vec<u64> = runs
        .iter()
        .flat_map(|&(count, lcn)| (0..count).map(move |index| lcn.unwrap() + index))
        .collect();
    let total = clusters.len() as u64;
    assert!(total > split && total > from, "{total} clusters");
    let runs_of = |range: std::ops::Range<u64>| {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for vcn in range {
            let lcn = clusters[vcn as usize];
            match runs.last_mut() {
                Some((count, first)) if *first + *count == lcn => *count += 1,
                _ => runs.push((1, lcn)),
            }
        }
        encode_runs(&runs)
    };
    let base = file_record(
        0,
        &[
            list_attribute(&[(0, 0, 1), (from, holder, 0)]),
            data_attribute(1, 0, split - 1, sizes, &runs_of(0..split)),
        ],
    );
    let extension = file_record(
        1 << 48,
        &[data_attribute(
            0,
            from,
            total - 1,
            [0; 3],
            &runs_of(from..total),
        )],
    );
    volume[mft..mft + 1024].copy_from_slice(&base);
    let at = clusters[holder as usize * 2] as usize * 512;
    assert_eq!(clusters[holder as usize * 2 + 1] as usize * 512, at + 512);
    volume[at..at + 1024].copy_from_slice(&extension);
    volume
}

#[test]
fn master_file_tables_continue_in_extension_records() {
    let original = volume();
    let expected: Vec<String> = scan(open(&original).unwrap().as_ref(), &original)
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    // Record 15 (reserved) holds the runs from cluster 32 (record 16) on.
    let volume = split_mft(32, 15, 32);
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, expected);
    let text = |path: &str| read(fs.as_ref(), &volume, find(&entries, path)).unwrap();
    assert_eq!(text("readme.txt"), b"hello from ntfs-3g\n");
    assert_eq!(text("Docs/numbers.txt"), numbers());
    assert_eq!(text("Fragments/b.bin"), fragments(1));
    // The record that holds the rest lies in it: never mapped.
    let unmapped = split_mft(30, 15, 30);
    assert_eq!(
        reason(open(&unmapped).unwrap_err()),
        "the NTFS master file table cannot be mapped"
    );
    // A gap between the pieces, and pieces that overlap.
    assert_eq!(
        reason(open(&split_mft(32, 15, 34)).unwrap_err()),
        "the NTFS master file table cannot be mapped"
    );
    assert_eq!(
        reason(open(&split_mft(32, 15, 30)).unwrap_err()),
        "the NTFS master file table is invalid"
    );
    // An extension record of another file.
    let mut foreign = split_mft(32, 15, 32);
    let mft = mft(&foreign);
    let at = mft + 15 * 1024;
    foreign[at + 0x20] = 5;
    assert_eq!(
        reason(open(&foreign).unwrap_err()),
        "the NTFS master file table is invalid"
    );
}

/// The compressed files of the fixture and the SHA-256 of their data as
/// `ntfscat` (which decompresses) read it when `generate.sh` made the volume.
fn compressed_digests() -> Vec<(&'static str, &'static str)> {
    include_str!("../../../tests/fixtures/vdisk/ntfs-compressed.sha256")
        .lines()
        .map(|line| line.split_once("  ").expect("digest  path"))
        .map(|(digest, path)| (path, digest))
        .collect()
}

pub(super) fn sha256(data: &[u8]) -> String {
    use sha2::Digest;
    use std::fmt::Write as _;
    sha2::Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[test]
fn compressed_files_read_like_ntfscat() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let digests = compressed_digests();
    assert_eq!(digests.len(), 7);
    for (path, digest) in digests {
        let entry = find(&entries, path);
        assert_eq!(
            entry.attributes.unwrap() & 0x800,
            0x800,
            "{path} compressed"
        );
        let data = read(fs.as_ref(), &volume, entry).unwrap();
        assert_eq!(data.len() as u64, entry.size, "{path}");
        assert_eq!(sha256(&data), digest, "{path}");
    }
    let text = |path: &str| read(fs.as_ref(), &volume, find(&entries, path)).unwrap();
    assert_eq!(text("Packed/packed.txt"), b"abcdefgh".repeat(4000));
    assert_eq!(text("Packed/text.txt").len(), 30000);
    // Units never written, and the unit past the initialized size, are
    // zeros.
    let holes = text("Packed/holes.bin");
    assert_eq!(holes.len(), 6 * 8192);
    assert!(holes.starts_with(b"holes, unit 00"));
    assert!(holes[8192..4 * 8192].iter().all(|&byte| byte == 0));
    assert!(holes[4 * 8192..].starts_with(b"after, unit 00"));
    assert!(holes[5 * 8192..].iter().all(|&byte| byte == 0));
    // Units that lie in turns on the disk.
    let one = text("Packed/one.txt");
    for unit in 0..5 {
        let line = format!("one, unit {unit:02} of a compressed file\n");
        assert!(one[unit * 8192..].starts_with(line.as_bytes()), "{unit}");
    }
}

/// Reads `count` bytes (fewer at the end) at `offset` of `reader`, seeking
/// there first.
fn read_at(reader: &mut DataReader<'_>, offset: u64, count: usize) -> Vec<u8> {
    assert_eq!(reader.seek(SeekFrom::Start(offset)).unwrap(), offset);
    let mut data = Vec::new();
    reader
        .by_ref()
        .take(count as u64)
        .read_to_end(&mut data)
        .unwrap();
    data
}

#[test]
fn compressed_files_read_at_any_offset() {
    let volume = volume();
    let fs = NtfsFs::open(&mut Cursor::new(&volume), volume.len() as u64).unwrap();
    let entries = scan(&fs, &volume);
    for (path, _) in compressed_digests() {
        let entry = find(&entries, path);
        let whole = read(&fs, &volume, entry).unwrap();
        let mut reader = fs
            .open_data(Box::new(Cursor::new(volume.clone())), entry.file, None)
            .unwrap()
            .0;
        // Forwards, backwards and across units, chunks and the end.
        let size = entry.size;
        let mut offsets = vec![0, 1, 4095, 4096, 8191, 8192, 8193, 12_345, 20_000];
        offsets.extend([size - 1, size, size + 10, 3 * 8192 - 7, 2 * 8192, 7, 33_333]);
        for offset in offsets {
            let read = read_at(&mut reader, offset, 5000);
            let from = (offset as usize).min(whole.len());
            let to = (from + 5000).min(whole.len());
            assert!(read == whole[from..to], "{path} at {offset}");
        }
        // From the end, and relative to the position.
        reader.seek(SeekFrom::End(-10)).unwrap();
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, whole[whole.len() - 10..]);
        reader.seek(SeekFrom::Start(100)).unwrap();
        reader.seek(SeekFrom::Current(-50)).unwrap();
        let mut piece = [0; 20];
        reader.read_exact(&mut piece).unwrap();
        assert_eq!(piece, whole[50..70]);
        assert!(reader.seek(SeekFrom::Current(-1000)).is_err());
    }
}

#[test]
fn compressed_data_past_the_initialized_size_reads_as_zeros() {
    let mut volume = volume();
    let original = {
        let fs = open(&volume).unwrap();
        let entries = scan(fs.as_ref(), &volume);
        read(fs.as_ref(), &volume, find(&entries, "Packed/text.txt")).unwrap()
    };
    let record = record_of(&volume, "text.txt");
    let data = attribute_of(&volume, record, 0x80);
    assert_eq!(le64(&volume, data + 0x38), 30000);
    volume[data + 0x38..data + 0x40].copy_from_slice(&10_000_u64.to_le_bytes());
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let read = read(fs.as_ref(), &volume, find(&entries, "Packed/text.txt")).unwrap();
    assert_eq!(read.len(), 30000);
    assert_eq!(read[..10_000], original[..10_000]);
    assert!(read[10_000..].iter().all(|&byte| byte == 0));
}

#[test]
fn unknown_compression_is_refused_with_the_reason() {
    let patched = |at: usize, value: u8| {
        let mut volume = volume();
        let record = record_of(&volume, "text.txt");
        let data = attribute_of(&volume, record, 0x80);
        volume[data + at] = value;
        let fs = open(&volume).unwrap();
        let entries = scan(fs.as_ref(), &volume);
        read(fs.as_ref(), &volume, find(&entries, "Packed/text.txt")).unwrap_err()
    };
    // Another format in the compression flags.
    let error = patched(0x0C, 0x02);
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(error.to_string().contains("unknown format"), "{error}");
    // Compression units of 2^21 clusters, or 2^255.
    for unit in [21, 255] {
        let error = patched(0x22, unit);
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("compression unit"), "{error}");
    }
}

/// Reads all of `stream` (`size` bytes) from `volume` in pieces of 1000
/// bytes.
fn read_stream(stream: &mut CompressedStream, volume: &[u8], size: u64) -> io::Result<Vec<u8>> {
    let mut cursor = Cursor::new(volume);
    let mut out = Vec::new();
    while (out.len() as u64) < size {
        let mut piece = vec![0; 1000.min(size as usize - out.len())];
        let count = stream.read_at(&mut cursor, out.len() as u64, &mut piece)?;
        assert!(count > 0);
        out.extend_from_slice(&piece[..count]);
    }
    Ok(out)
}

/// Units laid out in ways the fixture has none of: a compressed unit whose
/// clusters lie in two runs, a unit cut short by the end of the runs, and
/// damaged layouts.
#[test]
fn compression_units_of_any_layout_read() {
    const UNIT: usize = 8192;
    let extent = |start: usize, len: usize, at: Option<usize>| Extent {
        start: start as u64,
        len: len as u64,
        at: at.map(|at| at as u64),
    };
    let data: Vec<u8> = (0..3 * UNIT)
        .map(|n| b"0123456789abcdef"[(n / 16 + n / 1000) % 16])
        .collect();
    let mut packed = lznt1_compress(&data[..UNIT]);
    let stored = packed.len().next_multiple_of(512);
    assert!((1024..=2048).contains(&stored), "{stored}");
    packed.resize(stored, 0);
    // The volume: the compressed unit in two runs, its first cluster at 4096
    // and the rest at 1024; the second unit stored at 16384, the third (cut
    // short) at 32768.
    let mut volume = vec![0; 64 * 1024];
    volume[4096..4608].copy_from_slice(&packed[..512]);
    volume[1024..1024 + stored - 512].copy_from_slice(&packed[512..]);
    volume[16384..16384 + UNIT].copy_from_slice(&data[UNIT..2 * UNIT]);
    volume[32768..32768 + 4096].copy_from_slice(&data[2 * UNIT..2 * UNIT + 4096]);
    let extents = vec![
        extent(0, 512, Some(4096)),
        extent(512, stored - 512, Some(1024)),
        extent(stored, UNIT - stored, None),
        extent(UNIT, UNIT, Some(16384)),
        extent(2 * UNIT, 4096, Some(32768)),
    ];
    let size = (2 * UNIT + 4096) as u64;
    let mut stream = CompressedStream::new(extents.clone(), UNIT as u64, size);
    let read = read_stream(&mut stream, &volume, size).unwrap();
    assert!(read == data[..2 * UNIT + 4096]);
    let mut stream = CompressedStream::new(extents.clone(), UNIT as u64, 3 * UNIT as u64);
    let read = read_stream(&mut stream, &volume, 3 * UNIT as u64).unwrap();
    assert!(read[..2 * UNIT + 4096] == data[..2 * UNIT + 4096]);
    assert!(read[2 * UNIT + 4096..].iter().all(|&byte| byte == 0));
    // The unit cut short reads as zeros past the runs; a unit past them
    // fails.
    let mut stream = CompressedStream::new(extents.clone(), UNIT as u64, 4 * UNIT as u64);
    let error = read_stream(&mut stream, &volume, 4 * UNIT as u64).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    // A real cluster after a hole in a unit.
    let mut damaged = extents.clone();
    damaged[1] = extent(512, 512, None);
    damaged[2] = extent(1024, 512, Some(8192));
    damaged.insert(3, extent(1536, UNIT - 1536, None));
    let mut stream = CompressedStream::new(damaged, UNIT as u64, size);
    let error = read_stream(&mut stream, &volume, size).unwrap_err();
    assert!(error.to_string().contains("damaged"), "{error}");
    // Damaged compressed data.
    let mut garbage = volume.clone();
    garbage[4097] = 0x00;
    let mut stream = CompressedStream::new(extents, UNIT as u64, size);
    let error = read_stream(&mut stream, &garbage, size).unwrap_err();
    assert!(error.to_string().contains("damaged"), "{error}");
}

/// The byte ranges of the volume that hold the data of the compressed
/// files.
fn compressed_ranges(volume: &[u8]) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for (path, _) in compressed_digests() {
        let name = path.rsplit('/').next().unwrap();
        let record = record_of(volume, name);
        let data = attribute_of(volume, record, 0x80);
        let runs_at = data + usize::from(le16(volume, data + 0x20));
        let length = le32(volume, data + 4) as usize;
        let runs = decode_runs(&volume[runs_at..data + length], 512, volume.len() as u64).unwrap();
        for (clusters, lcn) in runs {
            if let Some(lcn) = lcn {
                let at = lcn as usize * 512;
                ranges.push(at..at + clusters as usize * 512);
            }
        }
    }
    ranges
}

/// Opens, scans and reads every file of `data` (a volume of `len` bytes),
/// which must neither panic nor take long.
pub(super) fn exercise(data: &[u8], len: u64) -> Result<(), TestCaseError> {
    let started = Instant::now();
    if let Ok(fs) = open_as(data, len) {
        let mut entries = Vec::new();
        let _ = fs.scan(
            &mut Cursor::new(data),
            limits(),
            &CancelToken::default(),
            &mut |entry| {
                entries.push(entry);
                Ok(())
            },
        );
        for entry in entries
            .iter()
            .filter(|entry| entry.kind == VolumeEntryKind::File)
        {
            let size = entry.size.min(4 << 20);
            if let Ok(mut reader) =
                fs.open_file(Box::new(Cursor::new(data.to_vec())), entry.file, size)
            {
                let _ = io::copy(&mut reader, &mut io::sink());
            }
            // Named streams: listed within their bounds, read up to their
            // size.
            if let Ok(extended) = fs.extended(&mut Cursor::new(data), entry.file) {
                prop_assert!(extended.streams().len() <= super::super::filesystem::MAX_STREAMS);
                for stream in extended.streams() {
                    if let Ok(reader) =
                        fs.open_stream(Box::new(Cursor::new(data)), entry.file, &stream.name)
                    {
                        let _ =
                            io::copy(&mut reader.take(stream.size.min(4 << 20)), &mut io::sink());
                    }
                }
            }
        }
    }
    prop_assert!(
        started.elapsed() < Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    /// Random byte flips in the metadata of the volume (the boot sector and
    /// the master file table: record headers, update sequences, attribute
    /// headers, file names, data runs, reparse points) never panic and never
    /// hang.
    #[test]
    fn damaged_volumes_never_panic(
        flips in prop::collection::vec((0_usize..96 * 1024, any::<u8>()), 1..40),
    ) {
        let mut volume = volume();
        let mft = mft(&volume);
        for (at, value) in flips {
            let at = if at < 1024 { at % 512 } else { mft + at - 1024 };
            volume[at] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Random byte flips in the file records of files and folders (one to
    /// three records: names, data runs, attribute lists, extension records,
    /// reparse points) never panic and never hang; the other files still read.
    #[test]
    fn damaged_file_records_never_panic(
        records in prop::collection::vec(16_usize..96, 1..4),
        flips in prop::collection::vec((0_usize..1024, any::<u8>()), 1..24),
    ) {
        let mut volume = volume();
        let mft = mft(&volume);
        for (index, (at, value)) in flips.into_iter().enumerate() {
            let record = records[index % records.len()];
            volume[mft + record * 1024 + at] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Random byte flips in the records that map a fragmented master file
    /// table (record 0 with its attribute list, and the extension record that
    /// holds the rest of its data runs) never panic and never hang.
    #[test]
    fn damaged_mft_maps_never_panic(
        flips in prop::collection::vec((0_usize..2048, any::<u8>()), 1..16),
    ) {
        let mut volume = split_mft(32, 15, 32);
        let mft = mft(&volume);
        for (at, value) in flips {
            let at = if at < 1024 { mft + at } else { mft + 14 * 1024 + at };
            volume[at] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Random byte flips in the clusters of the compressed files (chunk
    /// headers, flag bytes, back-references) never panic and never hang.
    #[test]
    fn damaged_compressed_data_never_panics(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..40),
    ) {
        let mut volume = volume();
        let bytes: Vec<usize> = compressed_ranges(&volume).into_iter().flatten().collect();
        for (index, value) in flips {
            volume[*index.get(&bytes)] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Volumes whose data ends early (reads past the end fail) never panic.
    #[test]
    fn truncated_volumes_never_panic(keep in 0_usize..(2 << 20)) {
        let volume = volume();
        exercise(&volume[..keep.min(volume.len())], volume.len() as u64)?;
    }
}

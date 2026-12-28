//! The metadata of NTFS volumes (`ntfs-meta.img`, made by `ntfs_tree.py
//! meta`): times, named streams and reparse points other than plain links.
#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;

use proptest::prelude::*;

use super::tests::{exercise, find, mft, open, read, record_of, scan, sha256};
use super::*;
use crate::archive::SpecialFile;
use crate::archive::vdisk::filesystem::NamedStream;
use crate::archive::vdisk::test_fixtures as fixtures;

fn volume() -> Vec<u8> {
    fixtures::vdisk("ntfs-meta.img")
}

/// The named streams of the fixture and the SHA-256 of their data as
/// `ntfscat` read them when `generate.sh` made the volume.
fn stream_digests() -> Vec<(&'static str, &'static str, &'static str)> {
    include_str!("../../../tests/fixtures/vdisk/ntfs-meta.sha256")
        .lines()
        .map(|line| line.split_once("  ").expect("digest  path"))
        .map(|(digest, stream)| {
            let (path, name) = stream.split_once(':').expect("path:stream");
            (path, name, digest)
        })
        .collect()
}

fn stream(
    fs: &dyn VolumeFs,
    volume: &[u8],
    entry: &VolumeEntry,
    name: &str,
) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    fs.open_stream(Box::new(Cursor::new(volume.to_vec())), entry.file, name)?
        .read_to_end(&mut data)?;
    Ok(data)
}

fn extended(fs: &dyn VolumeFs, volume: &[u8], entry: &VolumeEntry) -> Result<Extended, DiskError> {
    fs.extended(&mut Cursor::new(volume), entry.file)
}

fn seconds(time: Option<SystemTime>) -> u64 {
    time.unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// Creation, modification, access and MFT change times as `ntfsinfo` shows
/// them (`ntfs-meta.times`).
#[test]
fn times_match_ntfsinfo() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let listing = include_str!("../../../tests/fixtures/vdisk/ntfs-meta.times");
    let mut checked = 0;
    for line in listing.lines() {
        let fields: Vec<&str> = line.rsplitn(5, ' ').collect();
        let [accessed, changed, modified, created, path] = fields[..] else {
            panic!("bad line {line:?}");
        };
        let entry = find(&entries, path);
        assert_eq!(seconds(entry.created).to_string(), created, "{path}");
        assert_eq!(seconds(entry.modified).to_string(), modified, "{path}");
        assert_eq!(seconds(entry.changed).to_string(), changed, "{path}");
        assert_eq!(seconds(entry.accessed).to_string(), accessed, "{path}");
        checked += 1;
    }
    assert_eq!(checked, 4);
    // The fractions of a second (100 ns units) are kept.
    let times = find(&entries, "times.txt");
    assert_eq!(
        times.created,
        Some(UNIX_EPOCH + Duration::new(1_683_356_889, 123_456_700))
    );
    assert_eq!(
        times.accessed,
        Some(UNIX_EPOCH + Duration::new(1_738_555_506, 500_000_000))
    );
}

/// Named streams are listed with their sizes and read byte for byte as
/// `ntfscat` reads them: resident, non-resident, sparse and empty ones, and
/// ones whose attributes lie in extension records.
#[test]
fn named_streams_read_like_ntfscat() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    // Streams are not entries.
    assert!(entries.iter().all(|entry| !entry.path.contains(':')));
    let file = find(&entries, "streams.txt");
    assert_eq!(read(fs.as_ref(), &volume, file).unwrap(), b"main\n");
    let listed = extended(fs.as_ref(), &volume, file).unwrap();
    assert_eq!(listed.xattrs(), &[]);
    let streams = |entries: &[(&str, u64)]| {
        entries
            .iter()
            .map(|&(name, size)| NamedStream {
                name: name.into(),
                size,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        listed.streams(),
        streams(&[
            ("big", 88_000),
            ("empty", 0),
            ("sparse", 256 << 10),
            ("Zone.Identifier", 56),
        ])
    );
    let digests = stream_digests();
    assert_eq!(digests.len(), 8);
    for (path, name, digest) in digests {
        let entry = find(&entries, path);
        let data = stream(fs.as_ref(), &volume, entry, name).unwrap();
        assert_eq!(sha256(&data), digest, "{path}:{name}");
    }
    let zone = stream(fs.as_ref(), &volume, file, "Zone.Identifier").unwrap();
    assert!(zone.starts_with(b"[ZoneTransfer]\r\nZoneId=3\r\n"));
    let sparse = stream(fs.as_ref(), &volume, file, "sparse").unwrap();
    assert_eq!(sparse.len(), 256 << 10);
    assert!(sparse[..(256 << 10) - 4].iter().all(|&byte| byte == 0));
    assert!(sparse.ends_with(b"tail"));
    // A stream the file does not have; names are compared as stored.
    for missing in ["missing", "BIG", ""] {
        let error = stream(fs.as_ref(), &volume, file, missing).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{missing:?}");
    }
    // Files without streams have none; a reference no scan made fails.
    let times = find(&entries, "times.txt");
    assert!(extended(fs.as_ref(), &volume, times).unwrap().is_empty());
    let unknown = FileRef {
        offset: 1 << 40,
        aux: 0,
    };
    assert!(fs.extended(&mut Cursor::new(&volume), unknown).is_err());
    let folder = FileRef { offset: 5, aux: 7 };
    assert!(fs.extended(&mut Cursor::new(&volume), folder).is_err());
}

/// Regression: a file with more named streams than a file may carry (300,
/// in extension records) lists the first 256 and names the rest as left out
/// (Unpack reports them as skipped; the file itself unpacks); each stream
/// still reads when asked for by name.
#[test]
fn huge_stream_counts_are_bounded() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let many = find(&entries, "many streams.txt");
    let listed = extended(fs.as_ref(), &volume, many).unwrap();
    let names: Vec<String> = (0..300).map(|number| format!("s{number:03}")).collect();
    assert_eq!(
        listed
            .streams()
            .iter()
            .map(|stream| stream.name.clone())
            .collect::<Vec<_>>(),
        names[..256]
    );
    assert!(listed.streams().iter().all(|stream| stream.size == 3));
    assert_eq!(listed.omitted_streams(), &names[256..]);
    assert_eq!(listed.omitted_count(), 44);
    assert_eq!(read(fs.as_ref(), &volume, many).unwrap(), b"many\n");
    assert_eq!(stream(fs.as_ref(), &volume, many, "s000").unwrap(), b"000");
    assert_eq!(stream(fs.as_ref(), &volume, many, "s299").unwrap(), b"299");
}

/// Regression: of two streams of the same name (a damaged record), the
/// first is listed and read, the second named as left out.
#[test]
fn duplicate_stream_names_keep_the_first() {
    let mut volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let dup = find(&entries, "dup.txt").clone();
    let names = |extended: &Extended| {
        extended
            .streams()
            .iter()
            .map(|stream| stream.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&extended(fs.as_ref(), &volume, &dup).unwrap()),
        ["dup1", "dup2"]
    );
    // Renames dup2 to dup1 in the record (inside its first sector: no update
    // sequence to apply).
    let record = record_of(&volume, "dup.txt");
    let second: Vec<u8> = "dup2".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let at = (record..record + 1024)
        .find(|&at| volume[at..at + second.len()] == *second)
        .unwrap();
    assert!(at - record < 500);
    volume[at + 6] = b'1';
    let listed = extended(fs.as_ref(), &volume, &dup).unwrap();
    assert_eq!(names(&listed), ["dup1"]);
    assert_eq!(listed.omitted_streams(), ["dup1"]);
    assert_eq!(
        stream(fs.as_ref(), &volume, &dup, "dup1").unwrap(),
        b"first\n"
    );
}

/// Every reparse point of the fixture: links (with sanitised targets),
/// special files, and the others named in the properties.
#[test]
fn reparse_points_are_listed() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let kind = |path: &str| find(&entries, path).kind.clone();
    let link = |target: &str| VolumeEntryKind::Symlink(target.into());
    assert_eq!(kind("wsl link"), link("times.txt"));
    assert_eq!(kind("nfs link"), link("times.txt"));
    assert_eq!(kind("Escape/up"), link("../../outside"));
    assert_eq!(kind("Escape/unc"), link("\\\\server\\share"));
    assert_eq!(kind("Escape/drive"), link("C:\\Users"));
    assert_eq!(kind("Escape/rooted"), link("/etc/passwd"));
    assert_eq!(kind("Escape/inside"), link("../times.txt"));
    let special = |special| VolumeEntryKind::Special(special);
    assert_eq!(kind("socket"), special(SpecialFile::Socket));
    assert_eq!(kind("fifo"), special(SpecialFile::Fifo));
    assert_eq!(kind("device"), special(SpecialFile::CharDevice(None)));
    assert_eq!(
        kind("nfs device"),
        special(SpecialFile::CharDevice(Some(
            crate::archive::DeviceNumber { major: 1, minor: 3 }
        )))
    );
    let note = |path: &str| find(&entries, path).reparse.clone().unwrap_or_default();
    assert!(note("app.exe").starts_with("App execution alias of C:\\Program Files\\"));
    assert!(note("app.exe").ends_with("wt.exe"));
    assert_eq!(note("Cloud"), "Cloud folder");
    assert_eq!(kind("Cloud"), VolumeEntryKind::Dir);
    assert_eq!(
        note("Cloud/online-only.txt"),
        "Cloud file, online-only: data not on this disk"
    );
    assert_eq!(note("Cloud/local.txt"), "Cloud file, data on this disk");
    assert_eq!(note("wim.dll"), "Data in a WIM image (WIMBoot)");
    assert_eq!(note("wof.dll"), "Compressed by Windows (WOF, XPRESS4K)");
    assert_eq!(
        note("dedup.bin"),
        "Deduplicated: data in the chunk store of the volume"
    );
    assert_eq!(note("projected.txt"), "Projected file (ProjFS placeholder)");
    assert_eq!(note("hsm.bin"), "Reparse point with tag 0xC0000004");
    // Links and special files carry no note; ordinary files none.
    for path in ["socket", "wsl link", "Escape/up", "times.txt", "Escape"] {
        assert_eq!(find(&entries, path).reparse, None, "{path}");
    }
    for path in ["socket", "fifo", "wsl link", "Escape/drive"] {
        assert_eq!(find(&entries, path).size, 0, "{path}");
    }
}

/// Files whose data is on the disk read; the others fail and say why.
#[test]
fn reparse_point_data_reads_or_says_why() {
    let volume = volume();
    let fs = open(&volume).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let data = |path: &str| read(fs.as_ref(), &volume, find(&entries, path));
    assert_eq!(data("hsm.bin").unwrap(), b"stored data\n");
    assert_eq!(data("Cloud/local.txt").unwrap(), b"on this disk\n");
    assert_eq!(data("app.exe").unwrap(), b"");
    let online = find(&entries, "Cloud/online-only.txt");
    assert_eq!(online.size, 64 << 10);
    for (path, says) in [
        ("Cloud/online-only.txt", "online-only"),
        ("wim.dll", "WIM"),
        ("dedup.bin", "deduplicated"),
    ] {
        let entry = find(&entries, path);
        assert_eq!(
            entry.size,
            if path == "Cloud/online-only.txt" {
                64 << 10
            } else {
                8192
            }
        );
        let error = fs
            .open_file(
                Box::new(Cursor::new(volume.clone())),
                entry.file,
                entry.size,
            )
            .err()
            .unwrap_or_else(|| panic!("{path} read"));
        assert_eq!(error.kind(), io::ErrorKind::Unsupported, "{path}");
        assert!(error.to_string().contains(says), "{path}: {error}");
    }
    // A file compressed by Windows (XPRESS4K) reads decompressed.
    let wof = data("wof.dll").unwrap();
    assert_eq!(wof.len(), 8192);
    assert!(wof.starts_with(b"wof.dll, compressed by Windows\n"));
    // Without the offline attribute, a cloud file with holes is still not
    // all on the disk.
    let mut hydrated = volume.clone();
    let record = record_of(&hydrated, "online-only.txt");
    let standard = {
        let first = record + usize::from(le16(&hydrated, record + 0x14));
        assert_eq!(le32(&hydrated, first), STANDARD_INFORMATION);
        first + usize::from(le16(&hydrated, first + 0x14))
    };
    hydrated[standard + 0x21] &= !0x10;
    let fs = open(&hydrated).unwrap();
    let entries = scan(fs.as_ref(), &hydrated);
    let entry = find(&entries, "Cloud/online-only.txt");
    assert_eq!(
        entry.reparse.as_deref(),
        Some("Cloud file, data on this disk")
    );
    let error = read(fs.as_ref(), &hydrated, entry).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    /// Random byte flips in the records of the metadata volume (named
    /// streams, attribute lists of 300 streams, reparse points of every
    /// kind) never panic and never hang; streams stay within their bounds.
    #[test]
    fn damaged_metadata_records_never_panic(
        records in prop::collection::vec(16_usize..320, 1..4),
        flips in prop::collection::vec((0_usize..1024, any::<u8>()), 1..24),
    ) {
        let mut volume = volume();
        let mft = mft(&volume);
        for (index, (at, value)) in flips.into_iter().enumerate() {
            let record = records[index % records.len()];
            if let Some(byte) = volume.get_mut(mft + record * 1024 + at) {
                *byte ^= value | 1;
            }
        }
        exercise(&volume, volume.len() as u64)?;
    }
}

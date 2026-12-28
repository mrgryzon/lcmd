#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read, Seek, SeekFrom};

use proptest::prelude::*;

use super::super::test_builder::{Built, IsoBuilder};
use super::super::{DiscKind, classify, descriptor_ids, disc_kind, has_udf};
use super::{MAX_STUB_BYTES, MAX_STUB_FILES, is_stub};

/// What `disc_kind` says about `bytes`.
fn kind(bytes: &[u8]) -> Option<DiscKind> {
    let mut reader = Cursor::new(bytes);
    let descriptors = descriptor_ids(&mut reader, bytes.len() as u64).unwrap();
    disc_kind(&mut reader, bytes.len() as u64, &descriptors).unwrap()
}

/// A Windows-like stub: one small README in the ISO 9660 root.
fn stub() -> IsoBuilder {
    IsoBuilder::new("stub")
        .udf_bridge(true)
        .file("README.TXT", b"This disc contains a UDF file system.\r\n")
}

/// `built`'s bytes with `extra` zero bytes after the image (the space a UDF
/// tree would take).
fn padded(built: &Built, extra: usize) -> Vec<u8> {
    let mut bytes = built.bytes.clone();
    bytes.resize(bytes.len() + extra, 0);
    bytes
}

#[test]
fn the_udf_sequence_after_the_terminator_is_seen() {
    let built = stub().build();
    let ids = descriptor_ids(&mut Cursor::new(&built.bytes), built.bytes.len() as u64).unwrap();
    assert!(ids.iter().any(|id| &id[1..] == b"NSR02"), "{ids:?}");
    assert!(has_udf(&ids));
    assert_eq!(classify(&ids), Some(DiscKind::Iso9660));
    let plain = IsoBuilder::new("plain").file("a.txt", b"a").build();
    let ids = descriptor_ids(&mut Cursor::new(&plain.bytes), plain.bytes.len() as u64).unwrap();
    assert!(!has_udf(&ids));
}

#[test]
fn stub_bridges_are_udf() {
    assert_eq!(kind(&stub().build().bytes), Some(DiscKind::Udf));
    // Without Joliet, without Rock Ridge, and with nothing in the root at all.
    let plain = stub().joliet(false).rock_ridge(false).build();
    assert_eq!(kind(&plain.bytes), Some(DiscKind::Udf));
    let empty = IsoBuilder::new("empty").udf_bridge(true).build();
    assert_eq!(kind(&empty.bytes), Some(DiscKind::Udf));
    let mut few = IsoBuilder::new("few").udf_bridge(true);
    for index in 0..MAX_STUB_FILES {
        few = few.file(&format!("F{index}.TXT"), b"x");
    }
    assert_eq!(kind(&few.build().bytes), Some(DiscKind::Udf));
}

#[test]
fn complete_bridges_stay_iso_9660() {
    // Any folder in the root.
    let folders = stub().dir("sources").build();
    assert_eq!(kind(&folders.bytes), Some(DiscKind::Iso9660));
    let nested = stub().file("boot/bcd", b"bcd").build();
    assert_eq!(kind(&nested.bytes), Some(DiscKind::Iso9660));
    // More files than a stub has.
    let mut many = IsoBuilder::new("many").udf_bridge(true);
    for index in 0..=MAX_STUB_FILES {
        many = many.file(&format!("F{index}.TXT"), b"x");
    }
    assert_eq!(kind(&many.build().bytes), Some(DiscKind::Iso9660));
    // Files that make up much of the image.
    let big = IsoBuilder::new("big")
        .udf_bridge(true)
        .file("VIDEO.BIN", &[7; 8192])
        .build();
    assert_eq!(kind(&big.bytes), Some(DiscKind::Iso9660));
    assert_eq!(kind(&padded(&big, 1 << 20)), Some(DiscKind::Udf));
    // More than a stub's bytes, however large the image.
    let large = IsoBuilder::new("large")
        .udf_bridge(true)
        .file("DATA.BIN", &vec![1; MAX_STUB_BYTES as usize + 1])
        .build();
    assert_eq!(kind(&padded(&large, 64 << 20)), Some(DiscKind::Iso9660));
}

#[test]
fn images_without_udf_are_not_affected() {
    let built = IsoBuilder::new("no udf")
        .file("README.TXT", b"hello")
        .build();
    assert_eq!(kind(&padded(&built, 1 << 20)), Some(DiscKind::Iso9660));
}

#[test]
fn malformed_stubs_stay_iso_9660() {
    let built = stub().build();
    let primary = 16 * 2048;
    let root_record = primary + 156;
    // The root's extent outside the image.
    let mut bytes = built.bytes.clone();
    bytes[root_record + 2..root_record + 6].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(kind(&bytes), Some(DiscKind::Iso9660));
    // A root folder longer than a sector, or shorter than its `.` and `..`.
    for len in [4096_u32, 0, 34] {
        let mut bytes = built.bytes.clone();
        bytes[root_record + 10..root_record + 14].copy_from_slice(&len.to_le_bytes());
        assert_eq!(kind(&bytes), Some(DiscKind::Iso9660), "root length {len}");
    }
    // Another block size.
    let mut bytes = built.bytes.clone();
    bytes[primary + 128..primary + 130].copy_from_slice(&512_u16.to_le_bytes());
    assert_eq!(kind(&bytes), Some(DiscKind::Iso9660));
    // A malformed record in the root.
    let root = built.directories[""].0;
    let mut bytes = built.bytes.clone();
    let dot = usize::from(bytes[root]);
    let dotdot = usize::from(bytes[root + dot]);
    bytes[root + dot + dotdot + 32] = 255;
    assert_eq!(kind(&bytes), Some(DiscKind::Iso9660));
    // A root that is not a folder.
    let mut bytes = built.bytes.clone();
    bytes[root_record + 25] = 0;
    assert_eq!(kind(&bytes), Some(DiscKind::Iso9660));
}

/// A reader that counts the bytes read through it.
struct Counting<'a> {
    inner: Cursor<&'a [u8]>,
    read: usize,
}

impl Read for Counting<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count;
        Ok(count)
    }
}

impl Seek for Counting<'_> {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

/// `is_stub` returns without an error on in-memory images (every read is
/// checked against the image size first) and reads at most two descriptors
/// and two root sectors.
fn check_bounded(bytes: &[u8]) {
    let size = bytes.len() as u64;
    let descriptors = descriptor_ids(&mut Cursor::new(bytes), size).unwrap();
    let mut reader = Counting {
        inner: Cursor::new(bytes),
        read: 0,
    };
    is_stub(&mut reader, size, &descriptors).unwrap();
    assert!(reader.read <= 4 * 2048, "read {} bytes", reader.read);
    let mut reader = Cursor::new(bytes);
    disc_kind(&mut reader, size, &descriptors).unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn corrupted_stubs_never_panic(
        joliet in any::<bool>(),
        edits in prop::collection::vec(
            (0_usize..4, any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let built = stub().joliet(joliet).build();
        // The primary and Joliet descriptors, the primary root folder, and
        // anywhere from the descriptors on (the Joliet root included).
        let from = 16 * 2048;
        let ranges = [
            (from, 2048),
            (from + 2048, 2048),
            (built.directories[""].0, 2048),
            (from, built.bytes.len() - from),
        ];
        let mut bytes = built.bytes.clone();
        for (range, at, value) in edits {
            let (start, len) = ranges[range];
            bytes[start + at.index(len)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes);
    }

    #[test]
    fn random_bridges_never_panic(
        primary in prop::collection::vec(any::<u8>(), 2048),
        body in prop::collection::vec(any::<u8>(), 0..16_384),
    ) {
        let mut bytes = vec![0; 16 * 2048];
        let mut primary = primary;
        primary[0] = 1;
        primary[1..6].copy_from_slice(b"CD001");
        primary[128..130].copy_from_slice(&2048_u16.to_le_bytes());
        bytes.extend(primary);
        for (kind, id) in [(255, b"CD001"), (0, b"BEA01"), (0, b"NSR03"), (0, b"TEA01")] {
            let mut sector = vec![0; 2048];
            sector[0] = kind;
            sector[1..6].copy_from_slice(id);
            sector[6] = 1;
            bytes.extend(sector);
        }
        bytes.extend(body);
        check_bounded(&bytes);
    }
}

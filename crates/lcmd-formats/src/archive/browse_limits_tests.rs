//! The size limits of browsing: no absolute cap by default (members of
//! installation DVDs are larger than 1 GiB, their total larger than 4 GiB), the
//! compression ratio against each member's compressed size and the total
//! against the archive size, the output budget of decompressed streams, and the
//! optional caps a user sets in machine.toml.
use super::*;
use std::io::Cursor;
use zip::write::SimpleFileOptions;

const GIB: u64 = 1 << 30;

fn builder<'a>(
    location: &'a Location,
    config: &'a ArchivesConfig,
    archive_size: u64,
    cancel: &'a CancelToken,
) -> IndexBuilder<'a> {
    IndexBuilder::new(location, config, archive_size, cancel, None)
}

fn message(result: Result<(), VfsError>) -> String {
    result.unwrap_err().to_string()
}

fn list(name: &str, bytes: &[u8], config: ArchivesConfig) -> Result<Vec<Entry>, VfsError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, bytes).unwrap();
    let location = member_location(&Location::local(&path), Path::new(""));
    let mut entries = Vec::new();
    ArchiveVfs::new(config).read_dir(&location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })?;
    Ok(entries)
}

#[test]
fn large_members_and_totals_pass_without_a_cap() {
    let location = Location::local("/big.iso");
    let config = ArchivesConfig::default();
    let cancel = CancelToken::default();
    // A 6 GiB disc image with a 3.5 GiB and a 2 GiB file.
    let mut stored = builder(&location, &config, 6 * GIB, &cancel);
    stored
        .add_stored(b"sources/install.wim", Member::file(3 * GIB + GIB / 2))
        .unwrap();
    stored
        .add_stored(b"sources/boot.wim", Member::file(2 * GIB))
        .unwrap();
    assert!(stored.total() > 4 * GIB);
    // A 5 GiB compressed member of a 6 GiB 7z or ZIP archive.
    let mut packed = builder(&location, &config, 6 * GIB, &cancel);
    packed
        .add(b"backup.img", Member::file(5 * GIB), 4 * GIB)
        .unwrap();
    packed.add(b"second.img", Member::file(GIB), GIB).unwrap();
}

#[test]
fn the_ratio_still_bounds_members_and_totals() {
    let location = Location::local("/bomb.zip");
    let config = ArchivesConfig::default();
    let cancel = CancelToken::default();
    let builder = builder(&location, &config, 10 * GIB, &cancel);
    // One member against its compressed size.
    builder.check_sizes(1_000_000, 1_000_000, 1000).unwrap();
    assert!(
        message(builder.check_sizes(1_000_001, 1_000_001, 1000))
            .contains("compression ratio limit exceeded")
    );
    assert!(message(builder.check_sizes(1, 1, 0)).contains("ratio limit exceeded"));
    // All members together against the archive: members sharing their data
    // (overlapping ZIP entries) each pass their own ratio.
    builder.check_sizes(10, 10_000 * GIB, 10).unwrap();
    assert!(
        message(builder.check_sizes(10, 10_000 * GIB + 1, 10))
            .contains("compression ratio limit exceeded")
    );
}

#[test]
fn small_archives_keep_the_old_default_allowance() {
    // A VMDK descriptor or a differencing image of a few hundred bytes whose
    // disk lies in other files, a small first volume: what listed with the
    // old fixed caps (1 GiB a member, 4 GiB in all) still lists.
    let location = Location::local("/disk.vmdk");
    let config = ArchivesConfig::default();
    let cancel = CancelToken::default();
    let mut stored = builder(&location, &config, 500, &cancel);
    for name in ["a", "b", "c", "d"] {
        stored
            .add_stored(name.as_bytes(), Member::file(GIB))
            .unwrap();
    }
    assert!(message(stored.add_stored(b"e", Member::file(1))).contains("size limit exceeded"));
    let mut stored = builder(&location, &config, 500, &cancel);
    assert!(
        message(stored.add_stored(b"big", Member::file(GIB + 1))).contains("size limit exceeded")
    );
    let packed = builder(&location, &config, 500, &cancel);
    packed.check_sizes(500_000, 4 * GIB, 500).unwrap();
    assert!(message(packed.check_sizes(500_000, 4 * GIB + 1, 500)).contains("ratio limit"));
}

#[test]
fn stored_members_are_bounded_by_the_ratio_to_the_image() {
    let location = Location::local("/sparse.img");
    let config = ArchivesConfig {
        max_compression_ratio: 4,
        ..ArchivesConfig::default()
    };
    let cancel = CancelToken::default();
    let mut stored = builder(&location, &config, 2 * GIB, &cancel);
    // A sparse file of a disk image may be larger than the image, within the ratio.
    stored.add_stored(b"sparse", Member::file(6 * GIB)).unwrap();
    assert!(
        message(stored.add_stored(b"huge", Member::file(8 * GIB + 1)))
            .contains("size limit exceeded")
    );
    // Shared extents: the sum is bounded too.
    stored.add_stored(b"copy", Member::file(2 * GIB)).unwrap();
    assert!(message(stored.add_stored(b"more", Member::file(1))).contains("size limit exceeded"));
    // A ratio of 0 still lets stored members be as large as the image.
    let config = ArchivesConfig {
        max_compression_ratio: 0,
        ..ArchivesConfig::default()
    };
    let mut stored = builder(&location, &config, 8 * GIB, &cancel);
    stored.add_stored(b"whole", Member::file(8 * GIB)).unwrap();
    assert!(message(stored.add_stored(b"more", Member::file(1))).contains("size limit exceeded"));
}

#[test]
fn user_caps_are_enforced_and_named() {
    let location = Location::local("/capped.zip");
    let config = ArchivesConfig {
        max_entry_bytes: 100,
        max_total_bytes: 150,
        ..ArchivesConfig::default()
    };
    let cancel = CancelToken::default();
    let capped = builder(&location, &config, 10_000, &cancel);
    capped.check_sizes(100, 150, 100).unwrap();
    let entry = message(capped.check_sizes(101, 101, 101));
    assert!(
        entry.contains("max_entry_bytes")
            && entry.contains("100")
            && entry.contains("machine.toml"),
        "{entry}"
    );
    let total = message(capped.check_sizes(100, 151, 100));
    assert!(
        total.contains("max_total_bytes")
            && total.contains("150")
            && total.contains("machine.toml"),
        "{total}"
    );
    // Stored members: the caps are raised to the image size where it is larger.
    let mut stored = builder(&location, &config, 1000, &cancel);
    stored.add_stored(b"a", Member::file(1000)).unwrap();
    assert!(message(stored.add_stored(b"b", Member::file(1))).contains("max_total_bytes"));
    let mut stored = builder(&location, &config, 1000, &cancel);
    assert!(message(stored.add_stored(b"c", Member::file(1001))).contains("max_entry_bytes"));
}

#[test]
fn output_budget_follows_the_ratio_and_an_optional_total_cap() {
    let location = Location::local("/a.tar.gz");
    let cancel = CancelToken::default();
    let config = ArchivesConfig::default();
    assert_eq!(
        builder(&location, &config, 10 * GIB, &cancel).output_limit(),
        10 * GIB * 1000 + 10240
    );
    let capped = ArchivesConfig {
        max_total_bytes: 5000,
        max_entries: 10,
        ..ArchivesConfig::default()
    };
    assert_eq!(
        builder(&location, &capped, 10 * GIB, &cancel).output_limit(),
        5000 + 10 * 2048
    );
    assert_eq!(
        builder(&location, &capped, 1, &cancel).output_limit(),
        1000 + 10240
    );
}

/// A ZIP with one deflated member whose declared uncompressed size is
/// `declared` (local header and central directory both say so).
fn zip_declaring(declared: u32) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "bomb.bin",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(&[7; 1000]).unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    let local = bytes.windows(4).position(|w| w == b"PK\x03\x04").unwrap();
    let central = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    bytes[local + 22..local + 26].copy_from_slice(&declared.to_le_bytes());
    bytes[central + 24..central + 28].copy_from_slice(&declared.to_le_bytes());
    bytes
}

#[test]
fn zip_member_declaring_a_huge_size_is_refused_by_the_ratio() {
    let honest = list(
        "honest.zip",
        &zip_declaring(1000),
        ArchivesConfig::default(),
    )
    .unwrap();
    assert_eq!(honest.len(), 1);
    // 3.75 GiB from a few bytes: no size cap stops it, the ratio does.
    let error = list(
        "bomb.zip",
        &zip_declaring(0xF000_0000),
        ArchivesConfig::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
}

#[test]
fn compressed_tar_member_over_the_ratio_is_refused() {
    let mut tar = tar::Builder::new(Vec::new());
    let zeros = vec![0; 16 * 1024 * 1024];
    let mut header = tar::Header::new_gnu();
    header.set_size(zeros.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "zeros", &zeros[..]).unwrap();
    let packed = zstd::stream::encode_all(Cursor::new(tar.into_inner().unwrap()), 19).unwrap();
    assert!(packed.len() * 1000 < zeros.len(), "{}", packed.len());
    let error = list("zeros.tar.zst", &packed, ArchivesConfig::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("ratio limit exceeded"), "{error}");
}

#[test]
fn compressed_tar_stream_over_the_budget_is_refused() {
    // Thousands of empty members: their headers declare no data, so only the
    // output budget (archive size times the ratio) bounds the stream.
    let mut tar = tar::Builder::new(Vec::new());
    for index in 0..2000 {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, format!("f{index:05}"), &[][..])
            .unwrap();
    }
    let stream = tar.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&stream).unwrap();
    let packed = gz.finish().unwrap();
    let config = ArchivesConfig {
        max_compression_ratio: 2,
        ..ArchivesConfig::default()
    };
    assert!(packed.len() * 2 + 10240 < stream.len());
    let error = list("headers.tar.gz", &packed, config)
        .unwrap_err()
        .to_string();
    assert!(error.contains("limit exceeded"), "{error}");
    // With the default ratio the same archive lists.
    assert_eq!(
        list("headers.tar.gz", &packed, ArchivesConfig::default())
            .unwrap()
            .len(),
        2000
    );
}

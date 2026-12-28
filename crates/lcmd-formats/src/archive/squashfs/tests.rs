//! Hostile and odd images made by the builder: each must be read right or
//! fail with a reason. Images of real tools are tested in
//! `lcmd-core/tests/squashfs.rs`, random damage in
//! `tests/vdisk_corruption.rs`.
use std::io::Cursor;
use std::time::Instant;

use super::superblock::Superblock;
use super::*;

use crate::archive::squashfs_builder::{DIR, FILE, NONE, SYMLINK, SquashBuilder, sample};
use crate::archive::vdisk::test_fixtures as fixtures;

const LIMITS: ScanLimits = ScanLimits {
    max_entries: 200_000,
    max_depth: 64,
};

fn open(image: &[u8]) -> Result<SquashFs, String> {
    SquashFs::open(&mut Cursor::new(image), image.len() as u64).map_err(|error| error.to_string())
}

fn scan_with(image: &[u8], limits: ScanLimits) -> Result<Vec<VolumeEntry>, String> {
    let fs = open(image)?;
    let mut entries = Vec::new();
    fs.scan(
        &mut Cursor::new(image),
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )
    .map_err(|error| error.to_string())?;
    Ok(entries)
}

fn scan(image: &[u8]) -> Result<Vec<VolumeEntry>, String> {
    scan_with(image, LIMITS)
}

fn read(image: &[u8], entry: &VolumeEntry) -> Result<Vec<u8>, String> {
    let fs = open(image)?;
    let mut out = Vec::new();
    fs.open_file(Box::new(Cursor::new(image)), entry.file, entry.size)
        .and_then(|mut reader| reader.read_to_end(&mut out))
        .map_err(|error| error.to_string())?;
    Ok(out)
}

/// `image` with a root folder that holds `file` as `file`.
fn with_file(mut image: SquashBuilder, file: u64) -> Vec<u8> {
    let root = image.dir(&[(b"file", FILE, file)]);
    image.finish(root)
}

fn put(image: &mut [u8], at: usize, bytes: &[u8]) {
    image[at..at + bytes.len()].copy_from_slice(bytes);
}

#[test]
fn an_image_lists_and_reads() {
    let image = sample();
    let entries = scan(&image).unwrap();
    let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, ["docs", "readme.txt", "docs/leaf.txt"]);
    assert_eq!(
        read(&image, &entries[1]).unwrap(),
        b"hello from the builder\n"
    );
    assert_eq!(read(&image, &entries[2]).unwrap(), b"leaf\n");
    assert_eq!((entries[1].uid, entries[1].gid), (Some(1000), Some(100)));
    assert_eq!(entries[1].mode, Some(0o100_644));
}

#[test]
fn other_versions_byte_orders_and_compressors_are_refused_by_name() {
    let image = sample();
    for (major, minor) in [(3_u16, 1_u16), (2, 0), (1, 0), (4, 1), (5, 0)] {
        let mut old = image.clone();
        put(&mut old, 28, &major.to_le_bytes());
        put(&mut old, 30, &minor.to_le_bytes());
        let error = open(&old).unwrap_err();
        assert!(error.contains(&format!("{major}.{minor}")), "{error}");
    }
    let mut big = image.clone();
    put(&mut big, 0, b"sqsh");
    put(&mut big, 28, &3_u16.to_be_bytes());
    put(&mut big, 30, &0_u16.to_be_bytes());
    let error = open(&big).unwrap_err();
    assert!(error.contains("big-endian SquashFS 3.0"), "{error}");
    assert!(is_squashfs(&big));
    for id in [0_u16, 7, 0xFFFF] {
        let mut unknown = image.clone();
        put(&mut unknown, 20, &id.to_le_bytes());
        let error = open(&unknown).unwrap_err();
        assert!(error.contains(&format!("method {id}")), "{error}");
        assert!(facts(&unknown).len() > 2);
    }
}

#[test]
fn damaged_superblocks_are_refused() {
    let image = sample();
    let len = image.len() as u64;
    // (offset, bytes): the block size and its logarithm, no owner numbers,
    // every table outside, the tables out of order.
    let cases: [(usize, Vec<u8>); 10] = [
        (12, 3000_u32.to_le_bytes().to_vec()),
        (12, 0_u32.to_le_bytes().to_vec()),
        (22, 30_u16.to_le_bytes().to_vec()),
        (22, 63_u16.to_le_bytes().to_vec()),
        (26, 0_u16.to_le_bytes().to_vec()),
        (48, u64::MAX.to_le_bytes().to_vec()),
        (64, (len + 1).to_le_bytes().to_vec()),
        (64, (len - 1).to_le_bytes().to_vec()),
        (72, 10_u64.to_le_bytes().to_vec()),
        (56, (u64::MAX - 1).to_le_bytes().to_vec()),
    ];
    for (at, bytes) in cases {
        let mut damaged = image.clone();
        put(&mut damaged, at, &bytes);
        assert!(open(&damaged).is_err(), "{at}: {bytes:?}");
    }
    for cut in [0, 4, 95, 96, image.len() / 2, image.len() - 1] {
        assert!(open(&image[..cut]).is_err(), "cut to {cut}");
    }
    let error = open(&image[..image.len() - 1]).unwrap_err();
    assert!(error.contains("cut short"), "{error}");
    // The references: the root in no block, or not a folder.
    for root in [u64::MAX, 0xFFFF, 1 << 40, 0] {
        let mut damaged = image.clone();
        put(&mut damaged, 32, &root.to_le_bytes());
        assert!(open(&damaged).is_err(), "root {root:#x}");
    }
}

#[test]
fn folder_loops_are_found() {
    // A folder that holds itself.
    let mut image = SquashBuilder::new(4096);
    let own = image.next_inode();
    let looped = image.dir(&[(b"again", DIR, own)]);
    assert_eq!(looped, own);
    let root = image.dir(&[(b"loop", DIR, looped)]);
    let error = scan(&image.finish(root)).unwrap_err();
    assert!(error.contains("linked more than once"), "{error}");
    // The root itself.
    let mut image = SquashBuilder::new(4096);
    let root = image.next_inode();
    image.dir(&[(b"root", DIR, root)]);
    assert!(scan(&image.finish(root)).is_err());
    // One folder in two places (each level doubled: a bomb of names).
    let mut image = SquashBuilder::new(4096);
    let mut inner = image.dir(&[]);
    for _ in 0..40 {
        inner = image.dir(&[(b"a", DIR, inner), (b"b", DIR, inner)]);
    }
    let started = Instant::now();
    assert!(scan(&image.finish(inner)).is_err());
    assert!(started.elapsed().as_secs() < 5);
}

#[test]
fn depth_entries_names_and_targets_are_limited() {
    let mut image = SquashBuilder::new(4096);
    let mut inner = image.dir(&[]);
    for _ in 0..70 {
        inner = image.dir(&[(b"deeper", DIR, inner)]);
    }
    let error = scan(&image.finish(inner)).unwrap_err();
    assert!(error.contains("too deeply"), "{error}");
    let few = ScanLimits {
        max_entries: 2,
        ..LIMITS
    };
    assert!(scan_with(&sample(), few).is_err());
    // 64 levels of names of 200 bytes: paths of more than 4 KiB.
    let mut image = SquashBuilder::new(4096);
    let mut inner = image.dir(&[]);
    for _ in 0..40 {
        inner = image.dir(&[(&[b'n'; 200], DIR, inner)]);
    }
    let error = scan(&image.finish(inner)).unwrap_err();
    assert!(error.contains("too long"), "{error}");
    // A link target of more than 4 KiB, and one that says so but is not there.
    let mut image = SquashBuilder::new(4096);
    let link = image.symlink(&[b'x'; 5000]);
    let root = image.dir(&[(b"link", SYMLINK, link)]);
    assert!(scan(&image.finish(root)).is_err());
    for name in [&b"."[..], b"..", b"a/b", b"a\0b"] {
        let mut image = SquashBuilder::new(4096);
        let file = image.file(b"x");
        let root = image.dir(&[(name, FILE, file)]);
        assert!(scan(&image.finish(root)).is_err(), "{name:?}");
    }
}

#[test]
fn damaged_listings_and_inodes_fail() {
    // A run that is longer than allowed, one that ends early, a size that is
    // too small, too large, and more than there is.
    let mut image = SquashBuilder::new(4096);
    let file = image.file(b"x");
    let good = SquashBuilder::listing(&[(b"name", FILE, file)]);
    let size = u32::try_from(good.len()).unwrap() + 3;
    let mut long_run = good.clone();
    long_run[0..4].copy_from_slice(&256_u32.to_le_bytes());
    let mut huge_run = good.clone();
    huge_run[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut long_name = good.clone();
    long_name[18..20].copy_from_slice(&1000_u16.to_le_bytes());
    let mut far = good.clone();
    far[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    for (listing, size) in [
        (&long_run, size),
        (&huge_run, size),
        (&long_name, size),
        (&far, size),
        (&good, size - 1),
        (&good, size + 5),
        (&good, u32::MAX),
    ] {
        let mut image = SquashBuilder::new(4096);
        image.file(b"x");
        let root = image.raw_dir(listing, size);
        assert!(scan(&image.finish(root)).is_err(), "{listing:?} {size}");
    }
    // Sizes 0 to 3 are empty folders.
    for size in 0..=3 {
        let mut image = SquashBuilder::new(4096);
        let root = image.raw_dir(&[], size);
        assert_eq!(scan(&image.finish(root)).unwrap(), []);
    }
    // Inode types that do not exist, and an owner that is not in the table.
    for kind in [0_u16, 15, 0xFFFF] {
        let mut image = SquashBuilder::new(4096);
        let odd = image.raw_inode(kind, 0o644, &[0; 40]);
        let root = image.dir(&[(b"odd", FILE, odd)]);
        assert!(scan(&image.finish(root)).is_err(), "{kind}");
    }
    let mut image = SquashBuilder::new(4096);
    image.ids.truncate(1);
    let root = image.dir(&[]);
    assert!(open(&image.finish(root)).unwrap_err().contains("owner"));
}

#[test]
fn device_numbers_decode() {
    let mut image = SquashBuilder::new(4096);
    // Major 4095, minor 0x1_2345: the minor's upper bits come last.
    let rdev: u32 = 0x45 | (4095 << 8) | (0x123 << 20);
    let mut fields = 1_u32.to_le_bytes().to_vec();
    fields.extend(rdev.to_le_bytes());
    let node = image.raw_inode(4, 0o660, &fields);
    let root = image.dir(&[(b"disk", 4, node)]);
    let entries = scan(&image.finish(root)).unwrap();
    let VolumeEntryKind::Special(special) = &entries[0].kind else {
        panic!("{entries:?}");
    };
    assert_eq!(special.text(), "Block device 4095:74565");
    assert_eq!(entries[0].mode, Some(0o060_660));
}

#[test]
fn data_blocks_are_checked() {
    let block = [7_u8; 4096];
    let stored = |size: u32| size | 1 << 24;
    // (start or none for the data, size, blocks, what is wrong).
    let cases: [(Option<u64>, u32, Vec<u32>, &str); 9] = [
        (
            Some(u64::from(u32::MAX)),
            4096,
            vec![stored(4096)],
            "start outside",
        ),
        (None, 4096, vec![stored(4095)], "a short block"),
        (None, 4096, vec![stored(4097)], "a long block"),
        (None, 100, vec![stored(4096)], "more than the file"),
        (None, 4096, vec![0xFF_FFFF], "a huge compressed block"),
        (None, 4096, vec![1 << 24], "stored without bytes"),
        (None, 4096, vec![4096], "not compressed data"),
        (Some(0), 96, vec![stored(96)], "the superblock"),
        (None, u32::MAX, vec![], "a size without blocks"),
    ];
    for (start, size, blocks, what) in cases {
        let mut image = SquashBuilder::new(4096);
        let data = image.raw_data(&block);
        let file = image.file_inode(start.unwrap_or(data), size, (NONE, 0), &blocks);
        let image = with_file(image, file);
        let result = scan(&image).and_then(|entries| read(&image, &entries[0]));
        assert!(result.is_err(), "{what}");
    }
    // A hole reads as zeros without a byte in the image.
    let mut image = SquashBuilder::new(4096);
    let file = image.file_inode(96, 10_000, (NONE, 0), &[0, 0, 0]);
    let image = with_file(image, file);
    let entries = scan(&image).unwrap();
    assert_eq!(read(&image, &entries[0]).unwrap(), vec![0; 10_000]);
}

#[test]
fn a_file_of_exabytes_is_refused_when_listed() {
    let mut image = SquashBuilder::new(4096);
    // An extended file: start, size, sparse, links, fragment, offset, xattrs.
    let mut fields = Vec::new();
    for value in [96_u64, u64::MAX, 0] {
        fields.extend(value.to_le_bytes());
    }
    for value in [1_u32, NONE, 0, NONE] {
        fields.extend(value.to_le_bytes());
    }
    let file = image.raw_inode(9, 0o644, &fields);
    assert!(scan(&with_file(image, file)).is_err());
}

#[test]
fn fragments_are_checked() {
    let read_tail = |fragments: &dyn Fn(u64) -> Vec<(u64, u32)>, index: u32, offset: u32| {
        let mut image = SquashBuilder::new(4096);
        let data = image.raw_data(b"shared tail data");
        image.fragments = fragments(data);
        let file = image.file_inode(0, 4, (index, offset), &[]);
        let image = with_file(image, file);
        scan(&image).and_then(|entries| read(&image, &entries[0]))
    };
    let good = |data: u64| vec![(data, 16 | 1 << 24)];
    assert_eq!(read_tail(&good, 0, 7).unwrap(), b"tail");
    for (index, offset) in [(1, 0), (0, 13), (0, u32::MAX), (NONE - 1, 0)] {
        assert!(read_tail(&good, index, offset).is_err(), "{index} {offset}");
    }
    for bad in [
        (u64::MAX, 16 | 1 << 24),
        (0, 16 | 1 << 24),
        (1 << 40, 16 | 1 << 24),
        (96, 0),
        (96, u32::MAX),
    ] {
        assert!(read_tail(&|_| vec![bad], 0, 0).is_err(), "{bad:?}");
    }
}

#[test]
fn compressed_blocks_may_not_be_bombs() {
    use std::io::Write;
    // A data block of 4 KiB that unpacks to 3 MiB of zeros.
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&vec![0; 3 << 20]).unwrap();
    let packed = encoder.finish().unwrap();
    assert!(packed.len() < 4096);
    let mut image = SquashBuilder::new(4096);
    let data = image.raw_data(&packed);
    let field = u32::try_from(packed.len()).unwrap();
    let file = image.file_inode(data, 4096, (NONE, 0), &[field]);
    let image = with_file(image, file);
    let entries = scan(&image).unwrap();
    assert!(read(&image, &entries[0]).unwrap_err().contains("damaged"));
}

#[test]
fn every_compressor_stops_at_its_limit() {
    for (name, compression) in [
        ("gzip", codec::Compression::Zlib),
        ("xz", codec::Compression::Xz),
        ("lzma", codec::Compression::Lzma),
        ("lzo", codec::Compression::Lzo),
        ("lz4", codec::Compression::Lz4),
        ("zstd", codec::Compression::Zstd),
    ] {
        assert_eq!(compression.name(), name);
        let image = fixtures::vdisk(&format!("squashfs-{name}.squashfs"));
        // The first metadata block of the inode table.
        let at = usize::try_from(le64(&image, 64)).unwrap();
        let size = usize::from(u16::from_le_bytes([image[at], image[at + 1]]));
        assert!(size < 0x8000, "{name}: compressed");
        let packed = &image[at + 2..at + 2 + size];
        assert_eq!(compression.decompress(packed, 8192).unwrap().len(), 8192);
        assert!(compression.decompress(packed, 8191).is_err(), "{name}");
        assert!(
            compression.decompress(&packed[..size / 2], 8192).is_err(),
            "{name}"
        );
        assert!(compression.decompress(&[], 8192).is_err(), "{name}");
    }
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

#[test]
fn the_caches_stay_bounded() {
    let image = fixtures::vdisk("squashfs-lz4.squashfs");
    let fs = open(&image).unwrap();
    let mut entries = Vec::new();
    fs.scan(
        &mut Cursor::new(&image),
        LIMITS,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )
    .unwrap();
    assert!(fs.shared.metadata.cache.bytes() <= METADATA_CACHE);
    let limit = 4 * metadata::METADATA_BLOCK;
    let cache = metadata::Cache::new(limit);
    for at in 0..20 {
        // Tiny blocks count as whole ones, so there are never many of them.
        let data = vec![0; if at % 2 == 0 { 1 } else { 5000 }].into();
        cache.insert(at, metadata::Block { data, next: 0 });
        assert!(cache.bytes() <= limit && cache.blocks() <= 4);
    }
    assert!(cache.get(19).is_some() && cache.get(0).is_none());
}

#[test]
fn extended_attributes_are_read() {
    let image = fixtures::vdisk("squashfs-xz.squashfs");
    let fs = open(&image).unwrap();
    let entries = scan(&image).unwrap();
    let find = |path: &str| entries.iter().find(|entry| entry.path == path).unwrap();
    let mut volume = Cursor::new(&image);
    let extended = fs.extended(&mut volume, find("README.TXT").file).unwrap();
    assert_eq!(extended.xattrs().len(), 1);
    assert_eq!(extended.xattrs()[0].name, "user.comment");
    assert_eq!(extended.xattrs()[0].value, b"a comment");
    let none = fs.extended(&mut volume, find("Numbers.txt").file).unwrap();
    assert!(none.is_empty());
}

#[test]
fn a_cancelled_scan_stops() {
    let image = sample();
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = open(&image)
        .unwrap()
        .scan(&mut Cursor::new(&image), LIMITS, &cancel, &mut |_| Ok(()));
    assert!(matches!(result, Err(DiskError::Cancelled)));
}

/// Opening and listing an image with 100,000 files; prints the times (run with
/// `--nocapture`, in a release build for real numbers).
#[test]
fn a_hundred_thousand_files_list_quickly() {
    let mut image = SquashBuilder::new(131_072);
    let mut folders = Vec::new();
    for folder in 0..100 {
        let names: Vec<String> = (0..1000)
            .map(|n| format!("file {folder}-{n:04}.txt"))
            .collect();
        let inodes: Vec<u64> = names.iter().map(|_| image.file(b"content")).collect();
        let entries: Vec<(&[u8], u16, u64)> = names
            .iter()
            .zip(&inodes)
            .map(|(name, inode)| (name.as_bytes(), FILE, *inode))
            .collect();
        folders.push((format!("folder {folder:03}"), image.dir(&entries)));
    }
    let entries: Vec<(&[u8], u16, u64)> = folders
        .iter()
        .map(|(name, inode)| (name.as_bytes(), DIR, *inode))
        .collect();
    let root = image.dir(&entries);
    let image = image.finish(root);
    let started = Instant::now();
    open(&image).unwrap();
    let opened = started.elapsed();
    let entries = scan(&image).unwrap();
    println!("opened in {opened:?}, listed in {:?}", started.elapsed());
    assert_eq!(entries.len(), 100_100);
    assert!(started.elapsed().as_secs() < 30);
}

#[test]
fn the_superblock_of_real_images_parses() {
    let image = fixtures::vdisk("squashfs-plain.squashfs");
    let sb = Superblock::parse(&image[..SUPERBLOCK_LEN], image.len() as u64).unwrap();
    assert_eq!(sb.block_size, 131_072);
    assert_eq!(sb.fragments, 0);
    let facts = facts(&image);
    let compression = facts.iter().find(|fact| fact.label == "Compression");
    assert_eq!(compression.unwrap().value, "gzip");
}

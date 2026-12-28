//! Tests of the exFAT writer, on volumes of the test builder. Set
//! `LCMD_KEEP_IMAGES=DIR` to keep the written volumes in `DIR` (to check them
//! with `fsck.exfat -n`).
#![allow(clippy::cast_possible_truncation)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::super::test_builder::{
    Built, DEFAULT_MTIME, ExFatBuilder, UPCASE_CHECKSUM, UPCASE_TABLE,
};
use super::super::{ExFatEntry, ExFatError};
use super::*;

type Writer = ExFatWriter<Cursor<Vec<u8>>>;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_800_000_003_450)
}

fn cancel() -> CancelToken {
    CancelToken::default()
}

fn try_open_with(bytes: Vec<u8>, limits: Limits) -> Result<Writer> {
    let len = bytes.len() as u64;
    ExFatWriter::open(Cursor::new(bytes), Region::whole(len), limits, &cancel())
}

fn open(bytes: Vec<u8>) -> Writer {
    try_open_with(bytes, Limits::default()).unwrap()
}

fn bytes_of(writer: Writer) -> Vec<u8> {
    writer.into_inner().unwrap().into_inner()
}

/// The bytes of the volume `writer` writes to, as they are now.
fn bytes_now(writer: &mut Writer) -> Vec<u8> {
    writer.commit().unwrap();
    writer.get_ref().get_ref().clone()
}

/// Keeps a copy of `bytes` as `$LCMD_KEEP_IMAGES/name` for checks with real
/// tools.
fn keep(name: &str, bytes: &[u8]) {
    if let Some(dir) = std::env::var_os("LCMD_KEEP_IMAGES") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(std::path::Path::new(&dir).join(name), bytes).unwrap();
    }
}

fn put<D: Read + Write + Seek>(
    writer: &mut ExFatWriter<D>,
    path: &str,
    data: &[u8],
) -> Result<u64> {
    writer.write_file(
        path,
        &mut &data[..],
        Some(data.len() as u64),
        FileOptions::new(now()),
        &cancel(),
    )
}

/// Writes `data` without saying its size.
fn put_unsized<D: Read + Write + Seek>(
    writer: &mut ExFatWriter<D>,
    path: &str,
    data: &[u8],
) -> Result<u64> {
    writer.write_file(
        path,
        &mut &data[..],
        None,
        FileOptions::new(now()),
        &cancel(),
    )
}

fn scan(bytes: &[u8]) -> BTreeMap<String, ExFatEntry> {
    let volume =
        ExFatVolume::open(&mut Cursor::new(bytes), Region::whole(bytes.len() as u64)).unwrap();
    let mut entries = BTreeMap::new();
    volume
        .scan(
            &mut Cursor::new(bytes),
            Limits::default(),
            &cancel(),
            &mut |entry| {
                entries.insert(entry.path.clone(), entry);
                Ok::<(), ExFatError>(())
            },
        )
        .unwrap();
    entries
}

fn read_file(bytes: &[u8], entry: &ExFatEntry) -> Vec<u8> {
    let volume =
        ExFatVolume::open(&mut Cursor::new(bytes), Region::whole(bytes.len() as u64)).unwrap();
    let mut out = Vec::new();
    volume
        .file_reader(Cursor::new(bytes), entry.data, entry.size)
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// Path → `None` for folders, the contents for files.
fn tree(bytes: &[u8]) -> BTreeMap<String, Option<Vec<u8>>> {
    scan(bytes)
        .into_iter()
        .map(|(path, entry)| {
            let data = (!entry.is_dir).then(|| read_file(bytes, &entry));
            (path, data)
        })
        .collect()
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8 ^ seed).collect()
}

/// The volume is consistent and has no lost clusters.
fn assert_clean(writer: &mut Writer) -> Usage {
    let free = writer.free_clusters();
    let usage = writer.check(&cancel()).unwrap();
    assert_eq!(usage.lost, 0, "{usage:?}");
    assert_eq!(usage.free, free);
    assert_eq!(usage.free + usage.used, writer.geometry().clusters);
    usage
}

fn item(writer: &mut Writer, path: &str) -> Item {
    let (_, listing, index) = writer.locate(path).unwrap();
    listing.items[index].clone()
}

fn data_of(writer: &mut Writer, path: &str) -> Data {
    item(writer, path).data()
}

/// A 1 MiB volume (4 KiB clusters), a 4 KiB-sector volume, and one of
/// 512-byte clusters.
fn volumes() -> Vec<ExFatBuilder> {
    vec![
        ExFatBuilder::new(),
        ExFatBuilder::new()
            .sector_shift(12)
            .cluster_shift(0)
            .size(4 << 20),
        ExFatBuilder::new().cluster_shift(0).size(2 << 20),
    ]
}

#[test]
fn every_operation_round_trips_through_the_reader() {
    for (number, builder) in volumes().into_iter().enumerate() {
        let built = builder
            .label("VOL")
            .file("old.txt", b"old file")
            .file("Old folder/inner.bin", &pattern(3000, 1))
            .build();
        let mut writer = open(built.bytes);
        let free = writer.free_clusters();
        writer.create_dir("New folder", now()).unwrap();
        writer.create_dir("New folder/sub", now()).unwrap();
        writer.create_dir("UPPER", now()).unwrap();
        let written = put(&mut writer, "New folder/sub/data.bin", &pattern(70_000, 2)).unwrap();
        assert_eq!(written, 70_000);
        put(&mut writer, "empty.txt", b"").unwrap();
        let long = "A rather long Ünïcödé file name with emoji 😀 spread over entries.text";
        put(&mut writer, long, b"long").unwrap();
        put(&mut writer, "NOTES.TXT", &pattern(1500, 3)).unwrap();
        let mut options = FileOptions::new(now());
        options.overwrite = true;
        writer
            .write_file(
                "notes.txt",
                &mut &b"short now"[..],
                None,
                options,
                &cancel(),
            )
            .unwrap();
        writer.rename(long, "Renamed file.text").unwrap();
        writer.rename("old.txt", "UPPER/moved.txt").unwrap();
        writer.rename("New folder/sub", "UPPER/Sub moved").unwrap();
        writer.rename("Old folder/inner.bin", "inner.bin").unwrap();
        writer.remove_dir("Old folder").unwrap();
        writer.remove_file("empty.txt").unwrap();
        let mtime = UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME as u64);
        writer
            .set_times(
                "inner.bin",
                EntryTimes {
                    modified: Some(mtime),
                    ..EntryTimes::default()
                },
            )
            .unwrap();
        writer
            .set_attributes(
                "Renamed file.text",
                ATTR_HIDDEN | ATTR_READ_ONLY | ATTR_DIRECTORY,
            )
            .unwrap();
        let usage = assert_clean(&mut writer);
        assert!(usage.free < free, "{number}");
        let bytes = bytes_of(writer);
        keep(&format!("round-trip-{number}.img"), &bytes);
        let expected: BTreeMap<String, Option<Vec<u8>>> = [
            ("New folder", None),
            ("NOTES.TXT", Some(b"short now".to_vec())),
            ("Renamed file.text", Some(b"long".to_vec())),
            ("UPPER", None),
            ("UPPER/Sub moved", None),
            ("UPPER/Sub moved/data.bin", Some(pattern(70_000, 2))),
            ("UPPER/moved.txt", Some(b"old file".to_vec())),
            ("inner.bin", Some(pattern(3000, 1))),
        ]
        .into_iter()
        .map(|(path, data)| (path.to_owned(), data))
        .collect();
        assert_eq!(tree(&bytes), expected, "{number}");
        let entries = scan(&bytes);
        assert_eq!(entries["inner.bin"].modified, Some(mtime));
        assert_eq!(
            entries["Renamed file.text"].attributes,
            ATTR_HIDDEN | ATTR_READ_ONLY
        );
        assert_eq!(entries["UPPER"].attributes, ATTR_DIRECTORY);
        assert_eq!(entries["NOTES.TXT"].modified, Some(now()));
        // The written volume opens for writing again.
        let mut writer = open(bytes);
        assert_clean(&mut writer);
    }
}

#[test]
fn files_that_fit_a_free_run_are_contiguous() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    put(&mut writer, "a.bin", &pattern(20_000, 1)).unwrap();
    let data = data_of(&mut writer, "a.bin");
    assert!(data.contiguous);
    assert_eq!((data.size, data.valid), (20_000, 20_000));
    // Its FAT entries stay free.
    for cluster in data.first..data.first + 5 {
        assert_eq!(writer.fat_get(cluster).unwrap(), 0);
    }
    assert_eq!(item(&mut writer, "a.bin").raw[1][1], 0x03);
    // An empty file has no clusters.
    put(&mut writer, "empty", b"").unwrap();
    let raw = item(&mut writer, "empty").raw;
    assert_eq!(
        (raw[1][1], u32_at(&raw[1], 20), u64_at(&raw[1], 24)),
        (0x01, 0, 0)
    );
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    keep("contiguous.img", &bytes);
    assert_eq!(tree(&bytes)["a.bin"], Some(pattern(20_000, 1)));
}

/// A volume whose free clusters are split in runs of one by files of two
/// clusters each.
fn checkerboard() -> Writer {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    let mut index = 0;
    while writer.free_clusters() >= 3 {
        put(&mut writer, &format!("hole{index}"), b"..").unwrap();
        put(&mut writer, &format!("keep{index}"), &pattern(5000, 0)).unwrap();
        index += 1;
    }
    for hole in 0..index {
        writer.remove_file(&format!("hole{hole}")).unwrap();
    }
    writer
}

#[test]
fn files_without_a_free_run_are_chained() {
    let mut writer = checkerboard();
    let free = writer.free_clusters();
    assert!(free > 20, "{free}");
    let data = pattern(10 * 4096 + 7, 9);
    put(&mut writer, "chained.bin", &data).unwrap();
    let stored = data_of(&mut writer, "chained.bin");
    assert!(!stored.contiguous);
    assert_eq!(item(&mut writer, "chained.bin").raw[1][1], 0x01);
    assert_eq!(writer.free_clusters(), free - 11);
    assert_clean(&mut writer);
    writer.remove_file("chained.bin").unwrap();
    assert_eq!(writer.free_clusters(), free);
    put(&mut writer, "chained.bin", &data).unwrap();
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    keep("chained.img", &bytes);
    assert_eq!(tree(&bytes)["chained.bin"], Some(data));
}

#[test]
fn a_contiguous_file_that_must_grow_becomes_a_chain() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    // Unknown size: the file starts in the first free cluster, before a used
    // one.
    put(&mut writer, "first", b"1").unwrap();
    put(&mut writer, "blocker", b"2").unwrap();
    writer.remove_file("first").unwrap();
    writer.next_free = 2;
    let data = pattern(3 * 4096 + 100, 4);
    put_unsized(&mut writer, "grown.bin", &data).unwrap();
    let stored = data_of(&mut writer, "grown.bin");
    assert!(!stored.contiguous);
    let chain = writer.chain_prefix(stored.first, 4).unwrap();
    assert_eq!(chain.len(), 4);
    assert_eq!(chain[0], stored.first);
    assert_ne!(chain[1], chain[0] + 1, "{chain:?}");
    assert_eq!(writer.next(chain[3]).unwrap(), None);
    // A file whose next cluster is free stays contiguous.
    put_unsized(&mut writer, "straight.bin", &data).unwrap();
    assert!(data_of(&mut writer, "straight.bin").contiguous);
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    keep("grown.img", &bytes);
    let entries = tree(&bytes);
    assert_eq!(entries["grown.bin"], Some(data.clone()));
    assert_eq!(entries["straight.bin"], Some(data));
}

#[test]
fn folders_grow_across_clusters() {
    for (number, builder) in volumes().into_iter().enumerate() {
        let mut writer = open(builder.build().bytes);
        writer.create_dir("Dir", now()).unwrap();
        let mut expected = BTreeMap::from([("Dir".to_owned(), None)]);
        for index in 0..40 {
            let name = format!("Dir/A file with a long name number {index}.data");
            put(&mut writer, &name, &pattern(index + 1, 5)).unwrap();
            expected.insert(name, Some(pattern(index + 1, 5)));
        }
        let dir = data_of(&mut writer, "Dir");
        let cluster_bytes = writer.geometry().cluster_bytes;
        assert!(dir.size > cluster_bytes, "{number}");
        assert_eq!(dir.size % cluster_bytes, 0);
        assert_eq!(dir.valid, dir.size);
        // Files were written after the folder's first cluster: it became a
        // chain.
        assert!(!dir.contiguous, "{number}");
        writer
            .remove_file("Dir/A file with a long name number 3.data")
            .unwrap();
        expected.remove("Dir/A file with a long name number 3.data");
        // The root grows too.
        for index in 0..60 {
            let name = format!("Root entry {index}");
            writer.create_dir(&name, now()).unwrap();
            expected.insert(name, None);
        }
        let root = writer.root_dir();
        assert!(writer.read_listing(&root).unwrap().clusters.len() > 1);
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        keep(&format!("folders-{number}.img"), &bytes);
        assert_eq!(tree(&bytes), expected, "{number}");
    }
}

#[test]
fn a_folder_with_free_clusters_after_it_stays_contiguous() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    writer.create_dir("Dir", now()).unwrap();
    // Empty files take no clusters: the folder's next cluster stays free.
    for index in 0..300 {
        put(&mut writer, &format!("Dir/{index}"), b"").unwrap();
    }
    let dir = data_of(&mut writer, "Dir");
    assert!(dir.contiguous);
    // 300 sets of three entries.
    assert_eq!(dir.size, 8 * 4096);
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    keep("contiguous-folder.img", &bytes);
    assert_eq!(scan(&bytes).len(), 301);
}

#[test]
fn folders_stop_at_the_size_limit() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    writer.create_dir("D", now()).unwrap();
    let (_, listing, index) = writer.locate("D").unwrap();
    let dir = Writer::child_dir(&listing, &listing.items[index], &writer);
    let mut listing = writer.read_listing(&dir).unwrap();
    // Pretend the folder is at the limit, every slot in use.
    listing.slots = (MAX_DIR_BYTES / ENTRY as u64) as usize;
    listing.end = listing.slots;
    listing.used = vec![true; listing.slots];
    assert!(matches!(
        writer.growth(&listing, 3, None),
        Err(ExFatWriteError::DirectoryFull)
    ));
}

#[test]
fn names_are_hashed_and_sets_checksummed() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    let long = "x".repeat(255);
    for name in ["readme.TXT", "Ünïcödé", &long] {
        put(&mut writer, name, b"x").unwrap();
        let raw = item(&mut writer, name).raw;
        let units: Vec<u16> = name.encode_utf16().collect();
        assert_eq!(
            u16_at(&raw[1], 4),
            writer.upcase.name_hash(&units),
            "{name}"
        );
        assert_eq!(usize::from(raw[1][3]), units.len());
        assert_eq!(usize::from(raw[0][1]), 1 + units.len().div_ceil(15));
        let bytes: Vec<u8> = raw.iter().flatten().copied().collect();
        assert_eq!(super::super::set_checksum(&bytes), u16_at(&raw[0], 2));
    }
    // The hash of an upper-cased name is the same.
    let upcase = Upcase::ascii();
    let lower: Vec<u16> = "readme.txt".encode_utf16().collect();
    let upper: Vec<u16> = "README.TXT".encode_utf16().collect();
    assert_eq!(upcase.name_hash(&lower), upcase.name_hash(&upper));
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    keep("names.img", &bytes);
    assert_eq!(scan(&bytes).len(), 3);
}

#[test]
fn compressed_up_case_tables_are_read() {
    // a–z to A–Z, then 0xFFFF and a count (identity up to 0xDF), then à → À.
    let mut table: Vec<u16> = (0..0x61).collect();
    table.extend(0x41..=0x5A);
    table.extend([0xFFFF, 0xE0 - 0x7B]);
    table.push(0xC0);
    let bytes: Vec<u8> = table.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    let upcase = Upcase::parse(&bytes);
    assert_eq!(upcase.upper(u16::from(b'q')), u16::from(b'Q'));
    assert_eq!(upcase.upper(0x7B), 0x7B);
    assert_eq!(upcase.upper(0xDF), 0xDF);
    assert_eq!(upcase.upper(0xE0), 0xC0);
    assert_eq!(upcase.upper(0xE1), 0xE1);
    assert_eq!(upcase.upper(0xFFFF), 0xFFFF);
    // Garbage never panics.
    let _ = Upcase::parse(&[0xFF; 1001]);
    let _ = Upcase::parse(&[0x12; 4000]);
}

#[test]
fn names_are_checked() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    for (name, reason) in [
        ("a:b", NameError::Character(':')),
        ("what?", NameError::Character('?')),
        ("pipe|", NameError::Character('|')),
        ("tab\there", NameError::Character('\t')),
    ] {
        match put(&mut writer, name, b"") {
            Err(ExFatWriteError::InvalidName { reason: got, .. }) => {
                assert_eq!(got, reason, "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    assert!(matches!(
        put(&mut writer, "dir/../x", b""),
        Err(ExFatWriteError::InvalidName {
            reason: NameError::Dots,
            ..
        })
    ));
    // Names FAT refuses are fine.
    for name in ["CON", "trailing dot.", "trailing space "] {
        put(&mut writer, name, b"ok").unwrap();
    }
    assert!(matches!(
        writer.create_dir(&"x".repeat(256), now()),
        Err(ExFatWriteError::InvalidName {
            reason: NameError::TooLong,
            ..
        })
    ));
    writer.create_dir(&"y".repeat(255), now()).unwrap();
    assert!(matches!(
        writer.create_dir("/", now()),
        Err(ExFatWriteError::Root)
    ));
    assert_clean(&mut writer);
}

#[test]
fn collisions_ignore_case() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    put(&mut writer, "README.TXT", b"1").unwrap();
    put(&mut writer, "Long name.text", b"2").unwrap();
    for name in ["readme.txt", "Readme.Txt", "LONG NAME.TEXT"] {
        assert!(
            matches!(
                put(&mut writer, name, b"x"),
                Err(ExFatWriteError::AlreadyExists(_))
            ),
            "{name}"
        );
        assert!(
            matches!(
                writer.create_dir(name, now()),
                Err(ExFatWriteError::AlreadyExists(_))
            ),
            "{name}"
        );
    }
    // Paths match without regard to case; a case-only rename keeps the file.
    writer.rename("long NAME.text", "other.txt").unwrap();
    writer.rename("readme.TXT", "Readme.txt").unwrap();
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    let entries = tree(&bytes);
    assert_eq!(
        entries.keys().collect::<Vec<_>>(),
        ["Readme.txt", "other.txt"]
    );
    assert_eq!(entries["other.txt"], Some(b"2".to_vec()));
}

#[test]
fn overwriting_a_name_differing_in_case_keeps_the_existing_entry() {
    // "big.bin" overwrites `BIG.BIN` (the existing entry keeps its
    // name, as in Windows Explorer), leaving one entry; the volume's
    // (standard) up-case table also matches letters beyond ASCII.
    let mut writer = open(ExFatBuilder::new().build().bytes);
    put(&mut writer, "BIG.BIN", &pattern(5000, 1)).unwrap();
    put(&mut writer, "Été.txt", b"old").unwrap();
    let mut options = FileOptions::new(now());
    options.overwrite = true;
    for (name, data) in [("big.bin", pattern(7000, 2)), ("éTÉ.TXT", b"new".to_vec())] {
        writer
            .write_file(
                name,
                &mut &data[..],
                Some(data.len() as u64),
                options,
                &cancel(),
            )
            .unwrap();
    }
    assert!(matches!(
        put(&mut writer, "ÉTÉ.txt", b"x"),
        Err(ExFatWriteError::AlreadyExists(_))
    ));
    assert_clean(&mut writer);
    let entries = tree(&bytes_of(writer));
    assert_eq!(entries.keys().collect::<Vec<_>>(), ["BIG.BIN", "Été.txt"]);
    assert_eq!(entries["BIG.BIN"], Some(pattern(7000, 2)));
    assert_eq!(entries["Été.txt"], Some(b"new".to_vec()));
}

#[test]
fn volumes_get_the_standard_up_case_table_from_the_builder() {
    // The builder writes the table Windows and mkfs.exfat write (the
    // Linux driver refused the 128-unit ASCII table it wrote before).
    let built = ExFatBuilder::new().build();
    let writer = open(built.bytes);
    assert_eq!(writer.upcase, Upcase::standard());
}

#[test]
fn an_incomplete_up_case_table_falls_back_to_the_standard_one() {
    // A table that maps only ASCII (with a matching checksum) is replaced by
    // the standard table, as the Linux driver does; the volume stays
    // writable and names beyond ASCII collide as there.
    let mut built = ExFatBuilder::new().build();
    let cluster = upcase_cluster(&built);
    let entry = upcase_entry_offset(&built);
    let short: Vec<u8> = (0..128_u16)
        .map(|unit| {
            if (0x61..=0x7A).contains(&unit) {
                unit - 0x20
            } else {
                unit
            }
        })
        .flat_map(u16::to_le_bytes)
        .collect();
    let at = built.cluster_offset(cluster);
    built.bytes[at..at + short.len()].copy_from_slice(&short);
    let checksum = short.iter().fold(0_u32, |checksum, byte| {
        checksum.rotate_right(1).wrapping_add(u32::from(*byte))
    });
    built.bytes[entry + 4..entry + 8].copy_from_slice(&checksum.to_le_bytes());
    built.bytes[entry + 24..entry + 32].copy_from_slice(&(short.len() as u64).to_le_bytes());
    let mut writer = open(built.bytes);
    assert_eq!(writer.upcase, Upcase::standard());
    put(&mut writer, "é.txt", b"1").unwrap();
    assert!(matches!(
        put(&mut writer, "É.TXT", b"2"),
        Err(ExFatWriteError::AlreadyExists(_))
    ));
}

#[test]
fn a_full_volume_refuses_known_sizes_before_writing() {
    for (number, builder) in volumes().into_iter().enumerate() {
        let built = builder.file("KEEP.BIN", &pattern(1000, 4)).build();
        let mut writer = open(built.bytes.clone());
        let free = writer.free_bytes();
        let too_big = vec![1_u8; usize::try_from(free).unwrap() + 1];
        assert!(matches!(
            put(&mut writer, "big.bin", &too_big),
            Err(ExFatWriteError::NoSpace { available }) if available == free
        ));
        let after = bytes_of(writer);
        assert!(after == built.bytes, "{number}: the image changed");
        // An unknown size runs out while writing and frees what it took.
        let mut writer = open(after);
        let result = put_unsized(&mut writer, "big.bin", &too_big);
        assert!(
            matches!(result, Err(ExFatWriteError::NoSpace { .. })),
            "{result:?}"
        );
        assert_eq!(writer.free_bytes(), free);
        assert_clean(&mut writer);
        // Exactly the free space fits; then only empty files do.
        let exact = &too_big[1..];
        put(&mut writer, "big.bin", exact).unwrap();
        assert_eq!(writer.free_clusters(), 0);
        assert!(matches!(
            put(&mut writer, "one", b"1"),
            Err(ExFatWriteError::NoSpace { .. })
        ));
        put(&mut writer, "zero", b"").unwrap();
        assert!(matches!(
            writer.create_dir("folder", now()),
            Err(ExFatWriteError::NoSpace { .. })
        ));
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        keep(&format!("full-{number}.img"), &bytes);
        let entries = tree(&bytes);
        assert_eq!(entries["big.bin"].as_deref(), Some(exact));
        assert_eq!(entries["KEEP.BIN"], Some(pattern(1000, 4)));
        // The boot sector says the heap is full.
        assert_eq!(bytes[112], 100);
        // Deleting gives the space back.
        let mut writer = open(bytes);
        writer.remove_file("big.bin").unwrap();
        assert_eq!(writer.free_bytes(), free);
        assert_clean(&mut writer);
    }
}

/// Yields `data` in pieces; after `after` reads it cancels `token` or, without
/// one, fails.
struct Interrupting<'a> {
    data: &'a [u8],
    reads: usize,
    after: usize,
    token: Option<&'a CancelToken>,
}

impl Read for Interrupting<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        if self.reads > self.after {
            match self.token {
                Some(token) => token.cancel(),
                None => return Err(io::Error::other("source failed")),
            }
        }
        let count = buffer.len().min(self.data.len()).min(700);
        buffer[..count].copy_from_slice(&self.data[..count]);
        self.data = &self.data[count..];
        Ok(count)
    }
}

#[test]
fn interrupted_writes_free_their_clusters() {
    for mut writer in [open(ExFatBuilder::new().build().bytes), checkerboard()] {
        put(&mut writer, "OLD.BIN", &pattern(2000, 6)).unwrap();
        let before = tree(&bytes_now(&mut writer));
        let free = writer.free_clusters();
        let data = pattern(50_000, 7);
        let token = CancelToken::default();
        let mut source = Interrupting {
            data: &data,
            reads: 0,
            after: 30,
            token: Some(&token),
        };
        let result = writer.write_file(
            "new.bin",
            &mut source,
            Some(50_000),
            FileOptions::new(now()),
            &token,
        );
        assert!(
            matches!(result, Err(ExFatWriteError::Cancelled)),
            "{result:?}"
        );
        assert_eq!(writer.free_clusters(), free);
        let mut source = Interrupting {
            data: &data,
            reads: 0,
            after: 15,
            token: None,
        };
        let mut options = FileOptions::new(now());
        options.overwrite = true;
        let result = writer.write_file("OLD.BIN", &mut source, None, options, &cancel());
        assert!(
            matches!(result, Err(ExFatWriteError::Source(_))),
            "{result:?}"
        );
        assert_eq!(writer.free_clusters(), free);
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        assert_eq!(tree(&bytes), before);
    }
}

#[test]
fn overwriting_replaces_the_data_and_frees_the_old_clusters() {
    let built = ExFatBuilder::new()
        .file("file.bin", &pattern(10_000, 8))
        .fragmented("file.bin")
        .dir("DIR")
        .build();
    let mut writer = open(built.bytes);
    let free = writer.free_clusters();
    assert!(matches!(
        put(&mut writer, "FILE.BIN", b"new"),
        Err(ExFatWriteError::AlreadyExists(_))
    ));
    let mut options = FileOptions::new(now());
    options.overwrite = true;
    writer
        .write_file("FILE.BIN", &mut &b"new"[..], Some(3), options, &cancel())
        .unwrap();
    assert_eq!(writer.free_clusters(), free + 3 - 1);
    assert!(matches!(
        writer.write_file("dir", &mut &b""[..], Some(0), options, &cancel()),
        Err(ExFatWriteError::IsADirectory(_))
    ));
    writer
        .write_file("file.bin", &mut &b""[..], Some(0), options, &cancel())
        .unwrap();
    assert_eq!(writer.free_clusters(), free + 3);
    assert_eq!(data_of(&mut writer, "file.bin").first, 0);
    let attributes = item(&mut writer, "file.bin").attributes();
    assert_eq!(attributes, ATTR_ARCHIVE);
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    keep("overwrite.img", &bytes);
    assert_eq!(tree(&bytes)["file.bin"], Some(Vec::new()));
}

#[test]
fn removing_checks_the_kind_and_emptiness() {
    let built = ExFatBuilder::new()
        .file("DIR/FILE", b"x")
        .dir("EMPTY")
        .build();
    let upcase_clusters = UPCASE_TABLE.len().div_ceil(built.cluster_bytes);
    let mut writer = open(built.bytes);
    assert!(matches!(
        writer.remove_file("DIR"),
        Err(ExFatWriteError::IsADirectory(_))
    ));
    assert!(matches!(
        writer.remove_dir("DIR/FILE"),
        Err(ExFatWriteError::NotADirectory(_))
    ));
    assert!(matches!(
        writer.remove_dir("DIR"),
        Err(ExFatWriteError::DirectoryNotEmpty(_))
    ));
    assert!(matches!(
        writer.remove_file("DIR/FILE/x"),
        Err(ExFatWriteError::NotADirectory(_))
    ));
    assert!(matches!(
        writer.remove_file("none"),
        Err(ExFatWriteError::NotFound(_))
    ));
    assert!(matches!(writer.remove_dir(""), Err(ExFatWriteError::Root)));
    writer.remove_dir("empty").unwrap();
    writer.remove_file("dir/file").unwrap();
    writer.remove_dir("dir").unwrap();
    let usage = assert_clean(&mut writer);
    // Only the bitmap, the up-case table (the standard one, 5836 bytes) and
    // the root folder are left.
    assert_eq!(usage.used as usize, 2 + upcase_clusters);
    assert!(scan(&bytes_of(writer)).is_empty());
}

#[test]
fn times_and_attributes_are_set() {
    let mut writer = open(ExFatBuilder::new().build().bytes);
    writer.create_dir("Folder", now()).unwrap();
    let created = UNIX_EPOCH + Duration::from_millis(1_700_000_001_230);
    let modified = UNIX_EPOCH + Duration::from_millis(1_600_000_000_990);
    let mut options = FileOptions::new(created);
    options.modified = Some(modified);
    writer
        .write_file("file.txt", &mut &b"x"[..], Some(1), options, &cancel())
        .unwrap();
    let raw = item(&mut writer, "file.txt").raw;
    // Created: an odd second and 230 ms; the UTC offset (zero here) is valid.
    assert_eq!((raw[0][20], raw[0][22]), (123, 0x80));
    assert_eq!((raw[0][21], raw[0][23], raw[0][24]), (99, 0x80, 0x80));
    let accessed = UNIX_EPOCH + Duration::from_secs(1_750_000_000);
    writer
        .set_times(
            "FOLDER",
            EntryTimes {
                modified: Some(modified),
                created: Some(modified),
                accessed: Some(accessed),
            },
        )
        .unwrap();
    writer
        .set_attributes("Folder", ATTR_SYSTEM | 0xC0 | ATTR_DIRECTORY)
        .unwrap();
    writer.set_attributes("file.txt", 0).unwrap();
    assert!(matches!(
        writer.set_attributes("/", 0),
        Err(ExFatWriteError::Root)
    ));
    let entry = writer.entry("folder").unwrap();
    assert_eq!(
        (entry.path.as_str(), entry.is_dir, entry.attributes),
        ("Folder", true, ATTR_SYSTEM | ATTR_DIRECTORY)
    );
    let bytes = bytes_of(writer);
    let entries = scan(&bytes);
    assert_eq!(entries["Folder"].attributes, ATTR_SYSTEM | ATTR_DIRECTORY);
    assert_eq!(entries["Folder"].modified, Some(modified));
    assert_eq!(entries["Folder"].created, Some(modified));
    assert_eq!(entries["Folder"].accessed, Some(accessed));
    assert_eq!(entries["file.txt"].attributes, 0);
    assert_eq!(entries["file.txt"].modified, Some(modified));
    assert_eq!(entries["file.txt"].created, Some(created));
}

#[test]
fn depth_and_path_length_are_limited() {
    let limits = Limits {
        max_depth: 3,
        ..Limits::default()
    };
    let mut writer = try_open_with(ExFatBuilder::new().build().bytes, limits).unwrap();
    writer.create_dir("a", now()).unwrap();
    writer.create_dir("a/b", now()).unwrap();
    writer.create_dir("a/b/c", now()).unwrap();
    assert!(matches!(
        writer.create_dir("a/b/c/d", now()),
        Err(ExFatWriteError::PathTooDeep(_))
    ));
    put(&mut writer, "a/b/c/file", b"").unwrap();
    writer.create_dir("x", now()).unwrap();
    writer.create_dir("x/y", now()).unwrap();
    assert!(matches!(
        writer.rename("a/b", "x/y/b"),
        Err(ExFatWriteError::PathTooDeep(_))
    ));
    writer.rename("a/b/c", "x/y/c").unwrap();
    for (from, to) in [("a", "a/b/a"), ("x", "X/y/z")] {
        assert!(
            matches!(
                writer.rename(from, to),
                Err(ExFatWriteError::MoveIntoItself)
            ),
            "{from} -> {to}"
        );
    }
    assert!(matches!(
        writer.rename("a", "x"),
        Err(ExFatWriteError::AlreadyExists(_))
    ));
    assert!(matches!(
        writer.rename("a", "nowhere/a"),
        Err(ExFatWriteError::NotFound(_))
    ));
    assert_clean(&mut writer);

    let mut writer = open(ExFatBuilder::new().size(4 << 20).build().bytes);
    let long = "n".repeat(250);
    let mut path = String::new();
    for _ in 0..16 {
        path = if path.is_empty() {
            long.clone()
        } else {
            format!("{path}/{long}")
        };
        writer.create_dir(&path, now()).unwrap();
    }
    assert!(matches!(
        writer.create_dir(&format!("{path}/{}", "m".repeat(81)), now()),
        Err(ExFatWriteError::PathTooLong(_))
    ));
    let deepest = format!("{path}/{}", "f".repeat(80));
    assert_eq!(deepest.len(), MAX_PATH_BYTES);
    put(&mut writer, &deepest, b"deep").unwrap();
    assert!(matches!(
        writer.rename(&long, &"o".repeat(255)),
        Err(ExFatWriteError::PathTooLong(_))
    ));
    writer.rename(&long, "short").unwrap();
    assert_clean(&mut writer);
    assert_eq!(scan(&bytes_of(writer)).len(), 17);
}

#[test]
fn percent_in_use_is_kept_unless_not_available() {
    let built = ExFatBuilder::new().build();
    let mut bytes = built.bytes.clone();
    bytes[112] = 0;
    let mut writer = open(bytes);
    put(&mut writer, "half.bin", &vec![7; 120 * 4096]).unwrap();
    let used = built.clusters - writer.free_clusters();
    let bytes = bytes_of(writer);
    assert_eq!(u32::from(bytes[112]), used * 100 / built.clusters);
    // The backup boot region and the rest of the main one are untouched.
    assert_eq!(bytes[512 * 12..512 * 24], built.bytes[512 * 12..512 * 24]);
    assert_eq!(bytes[512..512 * 12], built.bytes[512..512 * 12]);
    let mut bytes = built.bytes.clone();
    bytes[112] = 0xFF;
    let mut writer = open(bytes);
    put(&mut writer, "a.bin", &[1; 9000]).unwrap();
    assert_eq!(bytes_of(writer)[112], 0xFF);
}

fn unsafe_reason(bytes: Vec<u8>) -> UnsafeVolume {
    match try_open_with(bytes, Limits::default()) {
        Err(ExFatWriteError::Unsafe(reason)) => reason,
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("opened"),
    }
}

fn sample() -> ExFatBuilder {
    ExFatBuilder::new()
        .file("one.bin", &pattern(9000, 12))
        .file("two.bin", &pattern(9000, 13))
        .file("dir/three.bin", &pattern(600, 14))
        .file("next.bin", &pattern(5000, 15))
        .no_fat_chain("next.bin")
}

/// Changes the entry set of `path` with `change` (its checksum fixed).
fn with_set(path: &str, change: impl FnOnce(&mut [u8])) -> Vec<u8> {
    let mut built = sample().build();
    let (at, len) = built.set_range(path);
    change(&mut built.bytes[at..at + len]);
    built.fix_set_checksum(path);
    built.bytes
}

/// Byte offset of the allocation bitmap (one cluster on test volumes).
fn bitmap_offset(built: &Built) -> usize {
    let root = built.cluster_offset(built.root_cluster);
    let entry = &built.bytes[root + 32..root + 64];
    assert_eq!(entry[0], 0x81);
    built.cluster_offset(u32_at(entry, 20))
}

fn upcase_cluster(built: &Built) -> u32 {
    let at = upcase_entry_offset(built);
    u32_at(&built.bytes[at..at + 32], 20)
}

/// Where the up-case table's entry is (a volume with one FAT).
fn upcase_entry_offset(built: &Built) -> usize {
    let at = built.cluster_offset(built.root_cluster) + 64;
    assert_eq!(built.bytes[at], 0x82);
    at
}

#[test]
fn unsafe_and_unsupported_volumes_are_refused() {
    assert_eq!(
        unsafe_reason(sample().dirty().build().bytes),
        UnsafeVolume::Dirty
    );
    // TexFAT: a bitmap entry missing, or both with the same identifier.
    let mut built = sample().texfat().build();
    let root = built.cluster_offset(built.root_cluster);
    built.bytes[root + 64] &= 0x7F;
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::Bitmap);
    let mut built = sample().texfat().build();
    built.bytes[root + 64 + 1] = 0;
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::Bitmap);
    let mut built = sample().build();
    built.bytes[106] |= 0x04;
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::MediaFailure);
    // Revision 1.10, in both boot regions.
    let mut built = sample().build();
    for region in 0..2 {
        built.bytes[region * 12 * 512 + 104] = 0x10;
        built.fix_boot_checksum(region);
    }
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::Revision);
    // The backup differs (the serial number), or the main region is damaged.
    let mut built = sample().build();
    built.bytes[12 * 512 + 100] ^= 1;
    built.fix_boot_checksum(1);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::BootRegion);
    let mut built = sample().build();
    built.bytes[600] ^= 1;
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::BootRegion);
    // The bitmap marks a file cluster free.
    let mut built = sample().build();
    let cluster = built.chains["two.bin"][1] as usize;
    let at = bitmap_offset(&built) + (cluster - 2) / 8;
    built.bytes[at] &= !(1 << ((cluster - 2) % 8));
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::BitmapMismatch);
    // The up-case table's checksum does not match.
    let mut built = sample().build();
    let at = built.cluster_offset(upcase_cluster(&built));
    built.bytes[at + 200] ^= 1;
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::UpcaseTable);
    // Two files share clusters, a chain loops, a chain is short, a free
    // cluster in a chain.
    let one = sample().build().chains["one.bin"].clone();
    let bytes = with_set("two.bin", |set| {
        set[52..56].copy_from_slice(&one[0].to_le_bytes());
    });
    assert_eq!(unsafe_reason(bytes), UnsafeVolume::CrossLinked);
    let mut built = sample().build();
    built.set_fat(one[1], one[0]);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::ChainLoop);
    let mut built = sample().build();
    built.set_fat(one[1], 0xFFFF_FFFF);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::ChainTooShort);
    let mut built = sample().build();
    built.set_fat(one[1], 0);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::InvalidChain);
    // A NoFatChain file running into another file.
    let next = sample().build().chains["next.bin"].clone();
    let bytes = with_set("next.bin", |set| {
        set[52..56].copy_from_slice(&(next[0] - 1).to_le_bytes());
    });
    assert_eq!(unsafe_reason(bytes), UnsafeVolume::CrossLinked);
    // A vendor extension entry in a set.
    let mut built = ExFatBuilder::new().file("one.bin", b"x").build();
    let (at, len) = built.set_range("one.bin");
    built.bytes[at + 1] += 1;
    built.bytes[at + len] = 0xE0;
    built.fix_set_checksum("one.bin");
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::UnknownEntries);
    // Lost clusters are fine.
    let mut built = sample().build();
    let at = bitmap_offset(&built);
    built.bytes[at + 25] = 0xFF;
    let mut writer = open(built.bytes);
    let usage = writer.check(&cancel()).unwrap();
    assert_eq!(usage.lost, 8);
}

#[test]
fn secondary_entries_left_by_an_interrupted_deletion_are_skipped() {
    // The File entry no longer in use, its Stream Extension and File Name
    // entries still are.
    let mut built = ExFatBuilder::new()
        .file("dir/gone.bin", &pattern(600, 1))
        .file("dir/kept.bin", b"kept")
        .build();
    let (at, len) = built.set_range("dir/gone.bin");
    built.bytes[at] &= 0x7F;
    let mut writer = open(built.bytes);
    // Its clusters are lost (still allocated, held by nothing).
    assert_eq!(writer.check(&cancel()).unwrap().lost, 1);
    put(&mut writer, "dir/new.bin", b"new").unwrap();
    let bytes = bytes_of(writer);
    // The new set took the free slots.
    assert_eq!(bytes[at], 0x85);
    assert!(
        bytes[at + 32..at + len]
            .iter()
            .step_by(32)
            .all(|&kind| kind & 0x80 != 0)
    );
    let tree = tree(&bytes);
    assert_eq!(tree["dir/new.bin"], Some(b"new".to_vec()));
    assert_eq!(tree["dir/kept.bin"], Some(b"kept".to_vec()));
    assert!(!tree.contains_key("dir/gone.bin"));
}

#[test]
fn a_folder_chain_longer_than_its_size_holds_lost_clusters() {
    // As an interrupted growth leaves it: a cluster linked, the size not
    // written.
    let mut writer = open(ExFatBuilder::new().dir("Dir").build().bytes);
    let dir = data_of(&mut writer, "Dir");
    let cluster = writer.find_run(1).unwrap();
    writer.take(cluster);
    writer.fat_set(cluster, END_OF_CHAIN).unwrap();
    writer.fat_set(dir.first, cluster).unwrap();
    let bytes = bytes_of(writer);
    assert!(scan(&bytes).contains_key("Dir"));
    let mut writer = open(bytes);
    assert_eq!(writer.check(&cancel()).unwrap().lost, 1);
    for index in 0..300 {
        put(&mut writer, &format!("Dir/{index}"), b"").unwrap();
    }
    assert_eq!(writer.check(&cancel()).unwrap().lost, 1);
    let bytes = bytes_of(writer);
    assert_eq!(scan(&bytes).len(), 301);
}

#[test]
fn cancelled_opening_stops() {
    let token = CancelToken::default();
    token.cancel();
    let bytes = ExFatBuilder::new().build().bytes;
    let len = bytes.len() as u64;
    let result = ExFatWriter::open(
        Cursor::new(bytes),
        Region::whole(len),
        Limits::default(),
        &token,
    );
    assert!(matches!(result, Err(ExFatWriteError::Cancelled)));
}

#[test]
fn a_region_of_a_larger_image_is_written_in_place() {
    let volume = ExFatBuilder::new().build().bytes;
    let mut image = vec![0xAA_u8; 4096];
    image.extend_from_slice(&volume);
    image.extend_from_slice(&[0xBB; 4096]);
    let region = Region {
        offset: 4096,
        len: volume.len() as u64,
    };
    let mut writer =
        ExFatWriter::open(Cursor::new(image), region, Limits::default(), &cancel()).unwrap();
    put(&mut writer, "inside.txt", b"inside").unwrap();
    writer.create_dir("folder", now()).unwrap();
    let image = bytes_of(writer);
    assert!(image[..4096].iter().all(|&byte| byte == 0xAA));
    assert!(image[image.len() - 4096..].iter().all(|&byte| byte == 0xBB));
    let inner = &image[4096..image.len() - 4096];
    assert_eq!(tree(inner)["inside.txt"], Some(b"inside".to_vec()));
}

// ----- TexFAT ----------------------------------------------------------------

type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// The FAT entries and the allocation bitmap of copy `index` (0 or 1) of the
/// `TexFAT` volume `built` describes, as `bytes` hold them.
fn copy_of(built: &Built, bytes: &[u8], index: usize) -> (Vec<u8>, Vec<u8>) {
    let fat = built.fats[index];
    let fat = bytes[fat..fat + (built.clusters as usize + 2) * 4].to_vec();
    let bitmap = built.cluster_offset(built.bitmaps[index]);
    (fat, bytes[bitmap..bitmap + built.bitmap_bytes].to_vec())
}

/// `bytes` with copy `index` of the FATs and bitmaps made the active one (the
/// `ActiveFat` bit lies outside the boot region checksum).
fn with_active(bytes: &[u8], index: u8) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes[106] = (bytes[106] & !1) | index;
    bytes
}

/// Reads copy `index` as the active one: the writer's checks on opening
/// (every chain valid and within the bitmap, no cluster held twice), how the
/// clusters are used, and the tree the reader lists.
fn view(bytes: &[u8], index: u8) -> Result<(Usage, Tree)> {
    let bytes = with_active(bytes, index);
    let mut writer = try_open_with(bytes.clone(), Limits::default())?;
    let usage = writer.check(&cancel())?;
    Ok((usage, tree(&bytes)))
}

/// Both copies are equal and each, read as the active one, describes the same
/// tree without lost clusters.
fn assert_copies_equal(built: &Built, bytes: &[u8], label: &str) {
    assert!(
        copy_of(built, bytes, 0) == copy_of(built, bytes, 1),
        "{label}: the copies differ"
    );
    let trees: Vec<Tree> = (0..2)
        .map(|index| {
            let (usage, tree) =
                view(bytes, index).unwrap_or_else(|error| panic!("{label}: copy {index}: {error}"));
            assert_eq!(usage.lost, 0, "{label}: copy {index}");
            tree
        })
        .collect();
    assert_eq!(trees[0], trees[1], "{label}");
}

#[test]
fn texfat_writes_keep_both_copies_equal() {
    for active in 0..2 {
        let built = sample().texfat().active_fat(active).build();
        keep(&format!("texfat-built-{active}.img"), &built.bytes);
        keep("exfat-built.img", &sample().build().bytes);
        assert_copies_equal(&built, &built.bytes, "built");
        let mut writer = open(built.bytes.clone());
        assert_eq!(writer.volume().geometry.fat_count, 2);
        assert_eq!(usize::from(writer.volume().geometry.active_fat), active);
        writer.create_dir("New", now()).unwrap();
        put(&mut writer, "New/data.bin", &pattern(30_000, 1)).unwrap();
        writer.rename("one.bin", "New/one.bin").unwrap();
        writer.remove_file("two.bin").unwrap();
        let mut options = FileOptions::new(now());
        options.overwrite = true;
        let data = pattern(12_000, 2);
        writer
            .write_file("next.bin", &mut &data[..], None, options, &cancel())
            .unwrap();
        // Enough entries to grow the folder.
        for index in 0..60 {
            put(&mut writer, &format!("dir/file {index}"), b"x").unwrap();
        }
        writer.remove_file("dir/three.bin").unwrap();
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        keep(&format!("texfat-active-{active}.img"), &bytes);
        let label = format!("active {active}");
        assert_copies_equal(&built, &bytes, &label);
        let tree = tree(&bytes);
        assert_eq!(tree["New/data.bin"], Some(pattern(30_000, 1)), "{label}");
        assert_eq!(tree["New/one.bin"], Some(pattern(9000, 12)), "{label}");
        assert_eq!(tree["next.bin"], Some(data.clone()), "{label}");
        assert_eq!(tree["dir/file 59"], Some(b"x".to_vec()), "{label}");
        assert!(!tree.contains_key("two.bin"), "{label}");
        // The boot regions are unchanged (but for `PercentInUse`): the
        // active FAT stays the same.
        for at in (0..24 * 512).filter(|&at| at != 112) {
            assert_eq!(bytes[at], built.bytes[at], "{label}: boot byte {at}");
        }
        // The volume opens for writing again, both ways round.
        for index in 0..2 {
            let mut writer = open(with_active(&bytes, index));
            assert_clean(&mut writer);
        }
    }
}

/// The up-case table entry of the root folder (`TableChecksum`, first
/// cluster, `DataLength`).
fn upcase_entry(built: &Built) -> (u32, u32, u64) {
    let root = built.cluster_offset(built.root_cluster);
    let entry = (0..8)
        .map(|slot| &built.bytes[root + slot * 32..root + slot * 32 + 32])
        .find(|entry| entry[0] == 0x82)
        .unwrap();
    (
        u32_at(entry, 4),
        u32_at(entry, 20),
        u64::from_le_bytes(entry[24..32].try_into().unwrap()),
    )
}

#[test]
fn texfat_builder_volumes_follow_the_specification() {
    // Windows' chkdsk crashed (heap corruption) or stopped with "An
    // unspecified error occurred (766f6c756d652e63 4bc)" on the TexFAT volumes
    // of these tests. The cause was the 128-unit ASCII up-case table the
    // builder first wrote, with one FAT as with two; with the
    // standard table chkdsk passes every one of them, also after lcmd's
    // changes. Check the fields chkdsk reads on both kinds of test volume
    // (4 KiB clusters, and the 512-byte clusters of the interrupted writes).
    let small = || ExFatBuilder::new().cluster_shift(0).size(512 << 10);
    for (label, builder, fats) in [
        ("one FAT", sample(), 1),
        ("TexFAT 0", sample().texfat().active_fat(0), 2),
        ("TexFAT 1", sample().texfat().active_fat(1), 2),
        ("small TexFAT 0", small().texfat().active_fat(0), 2),
        ("small TexFAT 1", small().texfat().active_fat(1), 2),
    ] {
        let built = builder.build();
        let bytes = &built.bytes;
        let sector = built.sector_bytes;
        // NumberOfFats, and ActiveFat in VolumeFlags.
        assert_eq!(usize::from(bytes[110]), fats, "{label}");
        assert_eq!(usize::from(bytes[106] & 1), built.active, "{label}");
        // The second FAT follows the first: FatOffset + FatLength.
        let fat_offset = u32_at(bytes, 80) as usize * sector;
        let fat_length = u32_at(bytes, 84) as usize * sector;
        for (index, start) in built.fats.iter().enumerate() {
            assert_eq!(*start, fat_offset + index * fat_length, "{label}");
        }
        assert!(
            fat_offset + fats * fat_length <= u32_at(bytes, 88) as usize * sector,
            "{label}: the FATs end before the cluster heap"
        );
        // VolumeChecksum over the main and the backup boot region.
        for region in 0..2 {
            let start = region * 12 * sector;
            let checksum = super::super::boot_checksum(&bytes[start..start + 11 * sector]);
            for at in (start + 11 * sector..start + 12 * sector).step_by(4) {
                assert_eq!(u32_at(bytes, at), checksum, "{label}: boot region {region}");
            }
        }
        // One allocation bitmap entry per FAT, BitmapFlags bit 0 its index.
        for index in 0..fats {
            let (start, len) = bitmap_range(&built, index as u8);
            assert_eq!(start, built.cluster_offset(built.bitmaps[index]), "{label}");
            assert_eq!(len, built.bitmap_bytes, "{label}");
        }
        // The standard up-case table, whole, with its checksum.
        let (checksum, first, len) = upcase_entry(&built);
        assert_eq!(checksum, UPCASE_CHECKSUM, "{label}");
        assert_eq!(len, UPCASE_TABLE.len() as u64, "{label}");
        let table = chain_bytes(&built, first, UPCASE_TABLE.len());
        assert_eq!(table, UPCASE_TABLE, "{label}");
        assert_eq!(open(bytes.clone()).upcase, Upcase::standard(), "{label}");
        if fats == 2 {
            assert_copies_equal(&built, bytes, label);
        }
    }
}

/// `len` bytes of the cluster chain from `first` (in the active FAT).
fn chain_bytes(built: &Built, first: u32, len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cluster = first;
    while out.len() < len {
        let at = built.cluster_offset(cluster);
        let take = (len - out.len()).min(built.cluster_bytes);
        out.extend_from_slice(&built.bytes[at..at + take]);
        cluster = built.fat(cluster);
    }
    out
}

#[test]
fn stale_inactive_copies_are_replaced_before_the_first_change() {
    for active in 0..2 {
        let built = sample()
            .texfat()
            .active_fat(active)
            .stale_inactive()
            .build();
        let inactive = 1 - active as u8;
        assert!(view(&built.bytes, inactive).is_err());
        let writer = open(built.bytes.clone());
        assert!(writer.mirror.as_ref().unwrap().stale);
        // Opening writes nothing, neither does a change of entries only.
        assert_eq!(bytes_of(writer), built.bytes);
        let mut writer = open(built.bytes.clone());
        writer.set_attributes("one.bin", ATTR_HIDDEN).unwrap();
        assert!(writer.mirror.as_ref().unwrap().stale);
        writer.create_dir("New", now()).unwrap();
        assert!(!writer.mirror.as_ref().unwrap().stale);
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        assert_copies_equal(&built, &bytes, &format!("active {active}"));
        assert!(tree(&bytes).contains_key("New"));
    }
}

/// The bytes of the allocation bitmap whose `BitmapIdentifier` is `index`
/// (start, length) on a `TexFAT` volume.
fn bitmap_range(built: &Built, index: u8) -> (usize, usize) {
    let root = built.cluster_offset(built.root_cluster);
    (0..8)
        .map(|slot| &built.bytes[root + slot * 32..root + slot * 32 + 32])
        .find(|entry| entry[0] == 0x81 && entry[1] & 1 == index)
        .map(|entry| {
            let len = usize::try_from(u64::from_le_bytes(entry[24..32].try_into().unwrap()));
            (built.cluster_offset(u32_at(entry, 20)), len.unwrap())
        })
        .unwrap()
}

#[test]
fn a_texfat_volume_changed_through_its_first_copy_is_refused_as_stale() {
    // The Linux driver writes both FATs but only the first bitmap.
    // On a volume whose second copy is active that leaves the active bitmap
    // stale: refused with its own reason, not as damaged (and without
    // suggesting fsck.exfat, which checks no volume with two FATs).
    let built = sample().texfat().active_fat(1).build();
    let mut writer = open(with_active(&built.bytes, 0));
    put(&mut writer, "linux.bin", &pattern(20_000, 3)).unwrap();
    writer.remove_file("one.bin").unwrap();
    let mut bytes = with_active(&bytes_of(writer), 1);
    let (at, len) = bitmap_range(&built, 1);
    bytes[at..at + len].copy_from_slice(&built.bytes[at..at + len]);
    assert_eq!(
        unsafe_reason(bytes.clone()),
        UnsafeVolume::StaleActiveBitmap
    );
    let message = crate::i18n::gettext(UnsafeVolume::StaleActiveBitmap.message());
    assert!(
        message.contains("TexFAT") && !message.contains("fsck"),
        "{message}"
    );
    // The copy the driver used is consistent.
    let mut writer = open(with_active(&bytes, 0));
    assert_clean(&mut writer);
    // A file cluster free in both bitmaps is damage, whichever copy is active.
    let (first, _) = bitmap_range(&built, 0);
    let cluster = built.chains["two.bin"][1] as usize;
    let mut damaged = built.bytes.clone();
    for start in [first, at] {
        damaged[start + (cluster - 2) / 8] &= !(1 << ((cluster - 2) % 8));
    }
    assert_eq!(unsafe_reason(damaged.clone()), UnsafeVolume::BitmapMismatch);
    assert_eq!(
        unsafe_reason(with_active(&damaged, 0)),
        UnsafeVolume::BitmapMismatch
    );
    // With the first copy active the driver's change is fine: the stale
    // second bitmap is brought up to date by the next change.
    let built = sample().texfat().active_fat(0).build();
    let mut writer = open(built.bytes.clone());
    put(&mut writer, "linux.bin", &pattern(20_000, 3)).unwrap();
    let mut bytes = bytes_of(writer);
    let (at, len) = bitmap_range(&built, 1);
    bytes[at..at + len].copy_from_slice(&built.bytes[at..at + len]);
    let mut writer = open(bytes);
    assert!(writer.mirror.as_ref().unwrap().stale);
    writer.create_dir("New", now()).unwrap();
    assert_clean(&mut writer);
    assert_copies_equal(&built, &bytes_of(writer), "first copy active");
}

#[test]
fn texfat_padding_entries_are_kept_in_any_folder() {
    let mut built = sample().texfat().build();
    let (at, len) = built.set_range("dir/three.bin");
    built.bytes[at + len] = 0xA1;
    let padding = at + len;
    let mut writer = open(built.bytes.clone());
    put(&mut writer, "dir/new.bin", b"new").unwrap();
    writer.remove_file("dir/three.bin").unwrap();
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    assert_eq!(bytes[padding], 0xA1);
    assert_eq!(tree(&bytes)["dir/new.bin"], Some(b"new".to_vec()));
    assert_copies_equal(&built, &bytes, "padding");
}

/// A device whose writes fail after `budget` of them: the failing write stores
/// the whole sectors of its first half (a torn write; disks write single
/// sectors atomically), and nothing after it lands.
struct Cut {
    data: Cursor<Vec<u8>>,
    budget: Option<usize>,
    made: usize,
    torn: bool,
}

impl Read for Cut {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.data.read(buffer)
    }
}

impl Seek for Cut {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.data.seek(from)
    }
}

impl Write for Cut {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.made += 1;
        if self.budget.is_none_or(|budget| self.made <= budget) {
            return self.data.write(buffer);
        }
        if !self.torn {
            self.torn = true;
            let start = self.data.position();
            let half = start + buffer.len() as u64 / 2;
            let end = half - half % 512;
            if end > start {
                self.data.write_all(&buffer[..(end - start) as usize])?;
            }
        }
        Err(io::Error::other("interrupted"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Change<'a> = dyn Fn(&mut ExFatWriter<Cut>) -> Result<()> + 'a;

/// Runs `change` on the volume `bytes`, its writes cut after `budget` of them;
/// returns the bytes and the number of writes made.
fn changed(bytes: &[u8], change: &Change<'_>, budget: Option<usize>) -> (Vec<u8>, usize) {
    let device = Cut {
        data: Cursor::new(bytes.to_vec()),
        budget: None,
        made: 0,
        torn: false,
    };
    let len = bytes.len() as u64;
    let mut writer =
        ExFatWriter::open(device, Region::whole(len), Limits::default(), &cancel()).unwrap();
    assert_eq!(writer.get_ref().made, 0, "opening writes nothing");
    writer.get_mut().budget = budget;
    let result = change(&mut writer);
    if budget.is_none() {
        result.unwrap();
    }
    let device = writer.device;
    (device.data.into_inner(), device.made)
}

/// Runs `change` on `start`, interrupted after every number of writes it
/// makes, and checks that each copy of the FAT and bitmap, read as the active
/// one, passes the writer's checks (at worst lost clusters) and that both
/// describe the tree before or after the change (or, when `loses_entry`, the
/// tree without the entry the change moves); and that the completed change
/// leaves both copies equal. Returns the volume after the change.
fn interrupt_everywhere(
    built: &Built,
    start: &[u8],
    label: &str,
    change: &Change<'_>,
    loses_entry: bool,
) -> Vec<u8> {
    let before = tree(start);
    let (done, total) = changed(start, change, None);
    let after = tree(&done);
    assert_ne!(before, after, "{label}");
    assert_copies_equal(built, &done, label);
    let common: Tree = before
        .iter()
        .filter(|(path, data)| after.get(*path) == Some(data))
        .map(|(path, data)| (path.clone(), data.clone()))
        .collect();
    for budget in 0..total {
        let (bytes, _) = changed(start, change, Some(budget));
        let trees: Vec<Tree> = (0..2)
            .map(|index| {
                view(&bytes, index)
                    .unwrap_or_else(|error| {
                        panic!("{label}: after {budget} of {total} writes, copy {index}: {error}")
                    })
                    .1
            })
            .collect();
        assert_eq!(trees[0], trees[1], "{label}: after {budget} writes");
        let tree = &trees[0];
        assert!(
            *tree == before || *tree == after || (loses_entry && *tree == common),
            "{label}: after {budget} of {total} writes: {:?}",
            tree.keys().collect::<Vec<_>>()
        );
    }
    done
}

#[test]
fn interrupted_texfat_writes_leave_both_copies_consistent() {
    let long = "L".repeat(220);
    for active in 0..2 {
        // 512-byte clusters: folders grow after a few entries.
        let built = ExFatBuilder::new()
            .cluster_shift(0)
            .size(512 << 10)
            .texfat()
            .active_fat(active)
            .file("a.txt", &pattern(700, 1))
            .file("b-hole", b"h")
            .file("c-blocker", b"b")
            .file("Dir/inner.bin", &pattern(1200, 2))
            .dir("Empty")
            .build();
        let hole = built.chains["b-hole"][0];
        let in_dir = format!("Dir/{long}");
        let in_new = format!("New/{long}");
        let steps: Vec<(&str, Box<Change<'_>>, bool)> = vec![
            (
                "create a folder",
                Box::new(|w| w.create_dir("New", now())),
                false,
            ),
            (
                "grow the root",
                Box::new(|w| put(w, &long, &pattern(1500, 3)).map(drop)),
                false,
            ),
            (
                "remove a file",
                Box::new(|w| w.remove_file("b-hole")),
                false,
            ),
            (
                "write a chained file",
                Box::new(move |w| {
                    w.next_free = hole;
                    put_unsized(w, "chained.bin", &pattern(3 * 512 + 100, 4)).map(drop)
                }),
                false,
            ),
            (
                "overwrite a file",
                Box::new(|w| {
                    let mut options = FileOptions::new(now());
                    options.overwrite = true;
                    let data = pattern(2000, 5);
                    w.write_file("a.txt", &mut &data[..], None, options, &cancel())
                        .map(drop)
                }),
                false,
            ),
            (
                "move a file",
                Box::new(|w| w.rename("chained.bin", "Dir/moved.bin")),
                true,
            ),
            (
                "grow a chained folder",
                Box::new(|w| put(w, &in_dir, b"d").map(drop)),
                false,
            ),
            (
                "grow a contiguous folder",
                Box::new(|w| put(w, &in_new, b"n").map(drop)),
                false,
            ),
            (
                "remove a folder",
                Box::new(|w| w.remove_dir("Empty")),
                false,
            ),
        ];
        keep(&format!("texfat-steps-built-{active}.img"), &built.bytes);
        let mut bytes = built.bytes.clone();
        for (name, change, loses_entry) in &steps {
            let label = format!("active {active}: {name}");
            bytes = interrupt_everywhere(&built, &bytes, &label, change.as_ref(), *loses_entry);
        }
        keep(&format!("texfat-steps-{active}.img"), &bytes);
        // The steps took the paths they were meant to.
        let mut writer = open(bytes.clone());
        assert!(!data_of(&mut writer, "Dir/moved.bin").contiguous);
        assert!(!data_of(&mut writer, "New").contiguous);
        assert!(!data_of(&mut writer, "Dir").contiguous);
        assert_clean(&mut writer);
        let tree = tree(&bytes);
        assert_eq!(tree["Dir/moved.bin"], Some(pattern(3 * 512 + 100, 4)));
        assert_eq!(tree["a.txt"], Some(pattern(2000, 5)));
        assert_eq!(tree[&long], Some(pattern(1500, 3)));
    }
}

#[test]
fn interrupted_copying_of_a_stale_inactive_copy_keeps_the_active_one() {
    let built = sample().texfat().active_fat(0).stale_inactive().build();
    let change: &Change<'_> = &|w| w.create_dir("New", now());
    let before = tree(&built.bytes);
    let (done, total) = changed(&built.bytes, change, None);
    let after = tree(&done);
    assert_copies_equal(&built, &done, "stale");
    for budget in 0..total {
        let (bytes, _) = changed(&built.bytes, change, Some(budget));
        let (_, tree) = view(&bytes, 0)
            .unwrap_or_else(|error| panic!("after {budget} of {total} writes: {error}"));
        assert!(tree == before || tree == after, "after {budget} writes");
    }
}

// ----- random operation sequences ------------------------------------------

const NAMES: [&str; 10] = [
    "a",
    "B",
    "readme.txt",
    "README.TXT",
    "long file name.txt",
    "Long File Name.TXT",
    "x.y.z",
    "日本.txt",
    "Folder with a much longer name than usual, over two name entries",
    "c d",
];

#[derive(Clone, Debug)]
enum Op {
    Mkdir(prop::sample::Index, usize),
    Write(prop::sample::Index, usize, usize, bool),
    Remove(prop::sample::Index),
    Rename(prop::sample::Index, prop::sample::Index, usize),
    Attributes(prop::sample::Index, u16),
}

fn op() -> impl Strategy<Value = Op> {
    let name = 0..NAMES.len();
    prop_oneof![
        (any::<prop::sample::Index>(), name.clone()).prop_map(|(at, name)| Op::Mkdir(at, name)),
        (
            any::<prop::sample::Index>(),
            name.clone(),
            0_usize..20_000,
            any::<bool>()
        )
            .prop_map(|(at, name, len, overwrite)| Op::Write(at, name, len, overwrite)),
        any::<prop::sample::Index>().prop_map(Op::Remove),
        (
            any::<prop::sample::Index>(),
            any::<prop::sample::Index>(),
            name
        )
            .prop_map(|(from, to, name)| Op::Rename(from, to, name)),
        (any::<prop::sample::Index>(), any::<u16>())
            .prop_map(|(at, bits)| Op::Attributes(at, bits)),
    ]
}

/// The model: path → `None` for folders, the contents for files.
type Model = BTreeMap<String, Option<Vec<u8>>>;

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The entry of `model` in `parent` named like `name` (without regard to
/// case: the names used differ in ASCII letters only).
fn sibling(model: &Model, parent: &str, name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    model
        .keys()
        .find(|path| {
            parent_of(path) == parent
                && path
                    .rsplit('/')
                    .next()
                    .is_some_and(|own| own.to_ascii_uppercase() == upper)
        })
        .cloned()
}

fn folders(model: &Model) -> Vec<String> {
    let mut folders = vec![String::new()];
    folders.extend(
        model
            .iter()
            .filter(|(_, data)| data.is_none())
            .map(|(path, _)| path.clone()),
    );
    folders
}

/// Errors allowed when the model expects success: running out of room.
fn out_of_room(error: &ExFatWriteError) -> bool {
    matches!(
        error,
        ExFatWriteError::NoSpace { .. } | ExFatWriteError::DirectoryFull
    )
}

fn below(path: &str, root: &str) -> bool {
    path == root || path.starts_with(&format!("{root}/"))
}

fn apply(writer: &mut Writer, model: &mut Model, op: &Op) {
    let all: Vec<String> = model.keys().cloned().collect();
    match op {
        Op::Mkdir(at, name) => {
            let parent = at.get(&folders(model)).clone();
            let path = join(&parent, NAMES[*name]);
            let result = writer.create_dir(&path, now());
            if sibling(model, &parent, NAMES[*name]).is_some() {
                assert!(
                    matches!(result, Err(ExFatWriteError::AlreadyExists(_))),
                    "{result:?}"
                );
            } else {
                match result {
                    Ok(()) => {
                        model.insert(path, None);
                    }
                    Err(error) => assert!(out_of_room(&error), "{path}: {error}"),
                }
            }
        }
        Op::Write(at, name, len, overwrite) => {
            let parent = at.get(&folders(model)).clone();
            let data = pattern(*len, *len as u8);
            let mut options = FileOptions::new(now());
            options.overwrite = *overwrite;
            let path = join(&parent, NAMES[*name]);
            let size = (len % 2 == 0).then_some(data.len() as u64);
            let result = writer.write_file(&path, &mut &data[..], size, options, &cancel());
            match sibling(model, &parent, NAMES[*name]) {
                Some(existing) if model[&existing].is_none() => {
                    assert!(
                        matches!(result, Err(ExFatWriteError::IsADirectory(_))),
                        "{result:?}"
                    );
                }
                Some(_) if !overwrite => {
                    assert!(
                        matches!(result, Err(ExFatWriteError::AlreadyExists(_))),
                        "{result:?}"
                    );
                }
                existing => match result {
                    Ok(_) => {
                        model.insert(existing.unwrap_or(path), Some(data));
                    }
                    Err(error) => assert!(out_of_room(&error), "{path}: {error}"),
                },
            }
        }
        Op::Remove(at) => {
            if all.is_empty() {
                return;
            }
            let path = at.get(&all).clone();
            if model[&path].is_some() {
                writer.remove_file(&path).unwrap();
                model.remove(&path);
            } else if model.keys().any(|other| parent_of(other) == path) {
                let result = writer.remove_dir(&path);
                assert!(
                    matches!(result, Err(ExFatWriteError::DirectoryNotEmpty(_))),
                    "{result:?}"
                );
            } else {
                writer.remove_dir(&path).unwrap();
                model.remove(&path);
            }
        }
        Op::Rename(from, to, name) => {
            if all.is_empty() {
                return;
            }
            let from = from.get(&all).clone();
            let parent = to.get(&folders(model)).clone();
            let target = join(&parent, NAMES[*name]);
            let result = writer.rename(&from, &target);
            let existing = sibling(model, &parent, NAMES[*name]);
            if model[&from].is_none() && below(&parent, &from) {
                assert!(
                    matches!(result, Err(ExFatWriteError::MoveIntoItself)),
                    "{result:?}"
                );
            } else if existing.as_ref().is_some_and(|existing| *existing != from) {
                assert!(
                    matches!(result, Err(ExFatWriteError::AlreadyExists(_))),
                    "{result:?}"
                );
            } else {
                match result {
                    Ok(()) => {
                        let moved: Vec<String> = model
                            .keys()
                            .filter(|path| below(path, &from))
                            .cloned()
                            .collect();
                        for path in moved {
                            let data = model.remove(&path).unwrap();
                            model.insert(format!("{target}{}", &path[from.len()..]), data);
                        }
                    }
                    Err(error) => assert!(out_of_room(&error), "{from} -> {target}: {error}"),
                }
            }
        }
        Op::Attributes(at, bits) => {
            if all.is_empty() {
                return;
            }
            writer
                .set_attributes(all[at.index(all.len())].as_str(), *bits)
                .unwrap();
        }
    }
}

fn small_volumes() -> [Built; 3] {
    [
        ExFatBuilder::new()
            .size(256 << 10)
            .file("seed.txt", b"seed")
            .build(),
        ExFatBuilder::new()
            .cluster_shift(0)
            .size(256 << 10)
            .dir("seed")
            .build(),
        ExFatBuilder::new()
            .size(256 << 10)
            .texfat()
            .active_fat(0)
            .file("seed.txt", b"seed")
            .build(),
    ]
}

/// Byte ranges holding metadata: the boot sector, the FATs, the first
/// clusters (the bitmaps, the up-case table, the root folder and more).
fn metadata_ranges(built: &Built) -> Vec<(usize, usize)> {
    let mut ranges = vec![(0, 512), (built.heap_start, 6 * built.cluster_bytes)];
    for &fat in &built.fats {
        ranges.push((fat, built.fat_bytes.min(4096)));
    }
    ranges
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn random_operations_keep_the_volume_consistent(
        volume in 0_usize..3,
        ops in prop::collection::vec(op(), 1..40),
    ) {
        let built = &small_volumes()[volume];
        let mut model = tree(&built.bytes);
        let mut writer = open(built.bytes.clone());
        for op in &ops {
            apply(&mut writer, &mut model, op);
        }
        let usage = writer.check(&cancel()).unwrap();
        prop_assert_eq!(usage.lost, 0);
        prop_assert_eq!(usage.free, writer.free_clusters());
        prop_assert_eq!(usage.free + usage.used, writer.geometry().clusters);
        let bytes = bytes_of(writer);
        if built.fats.len() == 2 {
            assert_copies_equal(built, &bytes, "random operations");
        }
        prop_assert_eq!(tree(&bytes), model);
    }

    #[test]
    fn corrupted_volumes_never_panic(
        volume in 0_usize..3,
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..16,
        ),
        ops in prop::collection::vec(op(), 0..8),
    ) {
        let builders = [
            ExFatBuilder::new(),
            ExFatBuilder::new().cluster_shift(0),
            ExFatBuilder::new().texfat().active_fat(0),
        ];
        let built = builders[volume]
            .clone()
            .size(256 << 10)
            .file("A long name.txt", &pattern(3000, 1))
            .file("DIR/INNER.BIN", &pattern(700, 2))
            .no_fat_chain("DIR/INNER.BIN")
            .dir("DIR/EMPTY")
            .build();
        let ranges = metadata_ranges(&built);
        let mut bytes = built.bytes.clone();
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            bytes[start + at.index(len)] = value;
        }
        let limits = Limits { max_records: 10_000, max_depth: 8 };
        if let Ok(mut writer) = try_open_with(bytes, limits) {
            let paths = ["A long name.txt", "DIR", "DIR/INNER.BIN", "DIR/EMPTY", "new"];
            for op in &ops {
                // Any result but a panic.
                let _ = match op {
                    Op::Mkdir(at, name) => {
                        writer.create_dir(&join(paths[at.index(paths.len())], NAMES[*name]), now())
                    }
                    Op::Write(at, _, len, overwrite) => {
                        let mut options = FileOptions::new(now());
                        options.overwrite = *overwrite;
                        let data = pattern(*len, 3);
                        writer
                            .write_file(paths[at.index(paths.len())], &mut &data[..], None, options, &cancel())
                            .map(|_| ())
                    }
                    Op::Remove(at) => writer
                        .remove_file(paths[at.index(paths.len())])
                        .or_else(|_| writer.remove_dir(paths[at.index(paths.len())])),
                    Op::Rename(from, to, name) => {
                        writer.rename(paths[from.index(paths.len())], &join(paths[to.index(paths.len())], NAMES[*name]))
                    }
                    Op::Attributes(at, bits) => writer.set_attributes(paths[at.index(paths.len())], *bits),
                };
            }
            let _ = writer.check(&cancel());
        }
    }
}

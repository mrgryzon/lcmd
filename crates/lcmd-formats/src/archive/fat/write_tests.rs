#![allow(clippy::cast_possible_truncation)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::super::test_builder::{Built, DEFAULT_MTIME, FatBuilder, Preset};
use super::super::{FatEntry, short_name};
use super::*;

type Writer = FatWriter<Cursor<Vec<u8>>>;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_002)
}

fn cancel() -> CancelToken {
    CancelToken::default()
}

fn try_open_with(bytes: Vec<u8>, limits: Limits) -> Result<Writer> {
    let len = bytes.len() as u64;
    FatWriter::open(
        Cursor::new(bytes),
        Region::whole(len),
        true,
        limits,
        &cancel(),
    )
}

fn open(bytes: Vec<u8>) -> Writer {
    try_open_with(bytes, Limits::default()).unwrap()
}

fn bytes_of(writer: Writer) -> Vec<u8> {
    writer.into_inner().unwrap().into_inner()
}

fn put(writer: &mut Writer, path: &str, data: &[u8]) -> Result<u64> {
    writer.write_file(
        path,
        &mut &data[..],
        Some(data.len() as u64),
        FileOptions::new(now()),
        &cancel(),
    )
}

fn scan(bytes: &[u8]) -> BTreeMap<String, FatEntry> {
    let volume = FatVolume::open(
        &mut Cursor::new(bytes),
        Region::whole(bytes.len() as u64),
        true,
    )
    .unwrap();
    let mut entries = BTreeMap::new();
    volume
        .scan(
            &mut Cursor::new(bytes),
            Limits::default(),
            &cancel(),
            &mut |entry| {
                entries.insert(entry.path.clone(), entry);
                Ok::<(), FatError>(())
            },
        )
        .unwrap();
    entries
}

fn read_file(bytes: &[u8], entry: &FatEntry) -> Vec<u8> {
    let volume = FatVolume::open(
        &mut Cursor::new(bytes),
        Region::whole(bytes.len() as u64),
        true,
    )
    .unwrap();
    let mut out = Vec::new();
    volume
        .file_reader(Cursor::new(bytes), entry.first_cluster, entry.size)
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
    usage
}

/// The items of the folder at `path`.
fn items(writer: &mut Writer, path: &str) -> Vec<Item> {
    let parts = components(path).unwrap();
    let folder = writer.folder(&parts).unwrap();
    writer.read_listing(folder.dir).unwrap().items
}

fn item(writer: &mut Writer, path: &str) -> Item {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    items(writer, parent)
        .into_iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("{path} not found"))
}

fn cluster_of(writer: &mut Writer, path: &str) -> u32 {
    let raw = item(writer, path).raw;
    writer.entry_cluster(&raw)
}

/// The 8.3 name of `path` (as stored, upper case) and whether it has a long name.
fn short_of(writer: &mut Writer, path: &str) -> (String, bool) {
    let item = item(writer, path);
    let mut raw = item.raw;
    raw[12] = 0;
    (short_name(&raw), item.first_slot != item.slot)
}

fn empty(preset: Preset) -> Built {
    FatBuilder::new(preset).build()
}

const PRESETS: [Preset; 5] = [
    Preset::Floppy1440,
    Preset::Floppy720,
    Preset::Fat16,
    Preset::Fat32Small,
    Preset::Fat32,
];

#[test]
fn every_operation_round_trips_through_the_reader() {
    for preset in PRESETS {
        let built = FatBuilder::new(preset)
            .label("VOL")
            .file("OLD.TXT", b"old file")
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
        put(&mut writer, "A long file name.text", b"long").unwrap();
        put(&mut writer, "NOTES.TXT", &pattern(1500, 3)).unwrap();
        // Overwrite, rename, move a file and a folder.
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
        writer
            .rename("A long file name.text", "Renamed file.text")
            .unwrap();
        writer.rename("OLD.TXT", "UPPER/moved.txt").unwrap();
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
        assert!(usage.free < free, "{preset:?}");
        let bytes = bytes_of(writer);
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
        assert_eq!(tree(&bytes), expected, "{preset:?}");
        let entries = scan(&bytes);
        assert_eq!(entries["inner.bin"].modified, Some(mtime));
        assert_eq!(
            entries["Renamed file.text"].attributes,
            ATTR_HIDDEN | ATTR_READ_ONLY
        );
        assert_eq!(entries["UPPER"].attributes, ATTR_DIRECTORY);
        assert_eq!(entries["NOTES.TXT"].modified, Some(now()));
        // The written image opens for writing again.
        let mut writer = open(bytes);
        assert_clean(&mut writer);
    }
}

#[test]
fn short_names_follow_the_windows_rules() {
    let mut writer = open(empty(Preset::Floppy1440).bytes);
    let cases = [
        ("README.TXT", "README.TXT", false),
        ("readme.md", "README.MD", false),
        ("Mixed.txt", "MIXED.TXT", true),
        ("lower.TXT", "LOWER.TXT", false),
        ("my.file.tar.gz", "MYFILE~1.GZ", true),
        (".bashrc", "BASHRC~1", true),
        ("a+b=c [1].txt", "A_B_C_~1.TXT", true),
        ("page.html", "PAGE~1.HTM", true),
        ("with space", "WITHSP~1", true),
        (" lead.txt", "LEAD~1.TXT", true),
        ("ünïcode.txt", "ÜN_COD~1.TXT", true),
        ("日本語.txt", "___~1.TXT", true),
        ("COM10", "COM10", false),
        ("~tilde", "~TILDE", false),
        ("x.verylongext", "X~1.VER", true),
    ];
    for (name, short, long) in cases {
        put(&mut writer, name, name.as_bytes()).unwrap();
        assert_eq!(
            short_of(&mut writer, name),
            (short.to_owned(), long),
            "{name}"
        );
    }
    let flags: Vec<(String, u8)> = items(&mut writer, "")
        .into_iter()
        .map(|item| (item.name, item.raw[12]))
        .filter(|(_, flags)| *flags != 0)
        .collect();
    assert_eq!(
        flags,
        [
            ("readme.md".to_owned(), 0x18),
            ("lower.TXT".to_owned(), 0x08),
            ("~tilde".to_owned(), 0x08)
        ]
    );
    // Numeric tails: ~1 to ~9, then the base gets shorter.
    for number in 1..=11 {
        let name = format!("Long file name {number}.txt");
        put(&mut writer, &name, b"x").unwrap();
        let expected = if number < 10 {
            format!("LONGFI~{number}.TXT")
        } else {
            format!("LONGF~{number}.TXT")
        };
        assert_eq!(short_of(&mut writer, &name), (expected, true), "{name}");
    }
    let bytes = bytes_of(writer);
    let entries = tree(&bytes);
    for (name, _, _) in cases {
        assert_eq!(entries[name], Some(name.as_bytes().to_vec()), "{name}");
    }
    assert_eq!(entries["Long file name 10.txt"], Some(b"x".to_vec()));
}

#[test]
fn stored_names_without_a_folder() {
    let none = |_: &[u8; 11]| false;
    let stored = stored_name("Mixed.txt", &none).unwrap();
    assert_eq!((&stored.short, stored.long), (b"MIXED   TXT", true));
    // A taken basis gets a tail even though it is a valid 8.3 name.
    let taken = |short: &[u8; 11]| short == b"MIXED   TXT";
    assert_eq!(
        &stored_name("Mixed.txt", &taken).unwrap().short,
        b"MIXED~1 TXT"
    );
    // Code page 437 letters are kept, upper-cased.
    assert_eq!(stored_name("åbc def", &none).unwrap().short[0], 0x8F);
    let all = |_: &[u8; 11]| true;
    assert_eq!(stored_name("a b", &all), None);
}

#[test]
fn names_are_checked() {
    let mut writer = open(empty(Preset::Floppy1440).bytes);
    for (name, reason) in [
        ("a:b", NameError::Character(':')),
        ("what?", NameError::Character('?')),
        ("pipe|", NameError::Character('|')),
        ("tab\there", NameError::Character('\t')),
        ("dot.", NameError::TrailingSpaceOrDot),
        ("space ", NameError::TrailingSpaceOrDot),
        ("CON", NameError::Reserved),
        ("con.txt", NameError::Reserved),
        ("Lpt1.doc", NameError::Reserved),
        ("aux", NameError::Reserved),
    ] {
        match put(&mut writer, name, b"") {
            Err(FatWriteError::InvalidName { reason: got, .. }) => {
                assert_eq!(got, reason, "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    let long = "x".repeat(256);
    assert!(matches!(
        writer.create_dir(&long, now()),
        Err(FatWriteError::InvalidName {
            reason: NameError::TooLong,
            ..
        })
    ));
    writer.create_dir(&"y".repeat(255), now()).unwrap();
    assert!(matches!(
        writer.create_dir("a/../b", now()),
        Err(FatWriteError::InvalidName {
            reason: NameError::Dots,
            ..
        })
    ));
    assert!(matches!(
        writer.create_dir("/", now()),
        Err(FatWriteError::Root)
    ));
    assert_clean(&mut writer);
}

#[test]
fn collisions_ignore_case_and_include_short_names() {
    let mut writer = open(empty(Preset::Floppy1440).bytes);
    put(&mut writer, "README.TXT", b"1").unwrap();
    put(&mut writer, "Long name.text", b"2").unwrap();
    for name in ["readme.txt", "Readme.Txt", "LONG NAME.TEXT", "longna~1.tex"] {
        assert!(
            matches!(
                put(&mut writer, name, b"x"),
                Err(FatWriteError::AlreadyExists(_))
            ),
            "{name}"
        );
        assert!(
            matches!(
                writer.create_dir(name, now()),
                Err(FatWriteError::AlreadyExists(_))
            ),
            "{name}"
        );
    }
    // Paths match without regard to case, by long or short name.
    writer.rename("LONGNA~1.TEX", "other.txt").unwrap();
    writer.rename("readme.TXT", "Readme.txt").unwrap();
    assert_eq!(
        short_of(&mut writer, "Readme.txt"),
        ("README.TXT".to_owned(), true)
    );
    let bytes = bytes_of(writer);
    let entries = tree(&bytes);
    assert_eq!(
        entries.keys().collect::<Vec<_>>(),
        ["Readme.txt", "other.txt"]
    );
}

#[test]
fn overwriting_a_name_differing_in_case_keeps_the_existing_entry() {
    // "big.bin" overwrites `BIG.BIN` (as Windows Explorer does,
    // the existing entry keeps its name), leaving one entry.
    let mut writer = open(empty(Preset::Fat16).bytes);
    put(&mut writer, "BIG.BIN", &pattern(5000, 1)).unwrap();
    put(&mut writer, "Ünïcode.txt", b"old").unwrap();
    let mut options = FileOptions::new(now());
    options.overwrite = true;
    for (name, data) in [
        ("big.bin", pattern(7000, 2)),
        ("üNÏCODE.TXT", b"new".to_vec()),
    ] {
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
    assert_clean(&mut writer);
    let entries = tree(&bytes_of(writer));
    assert_eq!(
        entries.keys().collect::<Vec<_>>(),
        ["BIG.BIN", "Ünïcode.txt"]
    );
    assert_eq!(entries["BIG.BIN"], Some(pattern(7000, 2)));
    assert_eq!(entries["Ünïcode.txt"], Some(b"new".to_vec()));
}

#[test]
fn names_match_with_simple_upper_case_mapping() {
    // One character for one, as Windows' up-case table: `ß` is not `SS`.
    assert!(super::super::same_name("straße.txt", "STRAßE.TXT"));
    assert!(!super::super::same_name("straße.txt", "STRASSE.TXT"));
    assert!(super::super::same_name("Ωmega é.TXT", "ωMEGA É.txt"));
    assert!(!super::super::same_name("a.txt", "a.txt."));
    let mut writer = open(empty(Preset::Floppy1440).bytes);
    put(&mut writer, "straße.txt", b"1").unwrap();
    put(&mut writer, "STRASSE.TXT", b"2").unwrap();
    assert!(matches!(
        put(&mut writer, "STRAßE.TXT", b"3"),
        Err(FatWriteError::AlreadyExists(_))
    ));
    assert_clean(&mut writer);
}

#[test]
fn a_full_volume_refuses_known_sizes_before_writing() {
    for preset in [Preset::Floppy1440, Preset::Fat16, Preset::Fat32Small] {
        let built = FatBuilder::new(preset)
            .file("KEEP.BIN", &pattern(1000, 4))
            .build();
        let mut writer = open(built.bytes.clone());
        let free = writer.free_bytes();
        let too_big = vec![1_u8; usize::try_from(free).unwrap() + 1];
        assert!(matches!(
            put(&mut writer, "big.bin", &too_big),
            Err(FatWriteError::NoSpace { available }) if available == free
        ));
        let after = bytes_of(writer);
        assert!(after == built.bytes, "{preset:?}: the image changed");
        // An unknown size runs out while writing and frees what it took.
        let mut writer = open(after);
        let result = writer.write_file(
            "big.bin",
            &mut &too_big[..],
            None,
            FileOptions::new(now()),
            &cancel(),
        );
        assert!(
            matches!(result, Err(FatWriteError::NoSpace { .. })),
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
            Err(FatWriteError::NoSpace { .. })
        ));
        put(&mut writer, "zero", b"").unwrap();
        assert!(matches!(
            writer.create_dir("folder", now()),
            Err(FatWriteError::NoSpace { .. })
        ));
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        let entries = tree(&bytes);
        assert_eq!(entries["big.bin"].as_deref(), Some(exact));
        assert_eq!(entries["KEEP.BIN"], Some(pattern(1000, 4)));
        // Deleting gives the space back.
        let mut writer = open(bytes);
        writer.remove_file("big.bin").unwrap();
        assert_eq!(writer.free_bytes(), free);
        assert_clean(&mut writer);
    }
}

#[test]
fn the_fixed_root_folder_fills_up() {
    let mut writer = open(empty(Preset::Floppy1440).bytes);
    for index in 0..223 {
        put(&mut writer, &format!("F{index}"), b"").unwrap();
    }
    // One slot is left: not enough for a long name.
    assert!(matches!(
        put(&mut writer, "a long name", b""),
        Err(FatWriteError::RootDirectoryFull)
    ));
    put(&mut writer, "LAST", b"").unwrap();
    assert!(matches!(
        writer.create_dir("MORE", now()),
        Err(FatWriteError::RootDirectoryFull)
    ));
    // Deleted slots are reused.
    writer.remove_file("F7").unwrap();
    writer.create_dir("MORE", now()).unwrap();
    assert_clean(&mut writer);
    assert_eq!(scan(&bytes_of(writer)).len(), 224);
    // A FAT32 root folder grows instead.
    let mut writer = open(empty(Preset::Fat32Small).bytes);
    for index in 0..300 {
        put(&mut writer, &format!("F{index}"), b"").unwrap();
    }
    let root = writer.root();
    assert!(writer.read_listing(root).unwrap().clusters.len() > 1);
    assert_clean(&mut writer);
    assert_eq!(scan(&bytes_of(writer)).len(), 300);
}

#[test]
fn folders_grow_across_clusters() {
    for preset in [Preset::Floppy1440, Preset::Fat16, Preset::Fat32Small] {
        let mut writer = open(empty(preset).bytes);
        writer.create_dir("Dir", now()).unwrap();
        let mut expected = BTreeMap::from([("Dir".to_owned(), None)]);
        for index in 0..60 {
            // Long names of three slots each.
            let name = format!("Dir/A file with a long name {index}.data");
            put(&mut writer, &name, &pattern(index, 5)).unwrap();
            expected.insert(name, Some(pattern(index, 5)));
        }
        let folder = writer.folder(&["Dir"]).unwrap();
        let listing = writer.read_listing(folder.dir).unwrap();
        assert!(listing.clusters.len() > 1, "{preset:?}");
        writer
            .remove_file("Dir/A file with a long name 3.data")
            .unwrap();
        expected.remove("Dir/A file with a long name 3.data");
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        assert_eq!(tree(&bytes), expected, "{preset:?}");
    }
}

#[test]
fn a_folder_that_reaches_the_slot_limit_is_full() {
    let mut writer = open(empty(Preset::Fat16).bytes);
    writer.create_dir("D", now()).unwrap();
    // 65 536 slots of 32 bytes: grow the folder's chain and fill it directly.
    let folder = writer.folder(&["D"]).unwrap();
    let mut listing = writer.read_listing(folder.dir).unwrap();
    let per_cluster = writer.slots_per_cluster();
    let missing = (MAX_DIR_SLOTS - listing.slots) / per_cluster;
    writer.grow(&mut listing, missing as u64).unwrap();
    let mut slot = [0_u8; ENTRY];
    slot[..11].copy_from_slice(b"X          ");
    slot[11] = ATTR_ARCHIVE;
    for index in 2..MAX_DIR_SLOTS {
        let offset = writer.slot_offset(&listing, index);
        let mut entry = slot;
        entry[..6].copy_from_slice(format!("{index:06}").as_bytes());
        writer.write(offset, &entry).unwrap();
    }
    writer.commit().unwrap();
    assert!(matches!(
        put(&mut writer, "D/one", b""),
        Err(FatWriteError::DirectoryFull)
    ));
    writer.remove_file("D/000100").unwrap();
    put(&mut writer, "D/ONE", b"").unwrap();
    assert_clean(&mut writer);
}

#[test]
fn moving_a_folder_updates_its_parent_entry() {
    for preset in [Preset::Floppy1440, Preset::Fat32Small] {
        let mut writer = open(empty(preset).bytes);
        writer.create_dir("A", now()).unwrap();
        writer.create_dir("B", now()).unwrap();
        writer.create_dir("A/C", now()).unwrap();
        put(&mut writer, "A/C/file", b"inside").unwrap();
        let dot_dot = |writer: &mut Writer, path: &str| {
            let cluster = cluster_of(writer, path);
            let mut raw = [0; ENTRY];
            let offset = writer.geometry().cluster_offset(cluster) + ENTRY as u64;
            writer.read(offset, &mut raw).unwrap();
            assert_eq!(&raw[..11], DOT_DOT);
            writer.entry_cluster(&raw)
        };
        let a = cluster_of(&mut writer, "A");
        let b = cluster_of(&mut writer, "B");
        assert_eq!(dot_dot(&mut writer, "A/C"), a);
        writer.rename("A/C", "B/C").unwrap();
        assert_eq!(dot_dot(&mut writer, "B/C"), b);
        writer.rename("B/C", "C").unwrap();
        assert_eq!(dot_dot(&mut writer, "C"), 0);
        writer.rename("C", "A/Renamed C").unwrap();
        assert_eq!(dot_dot(&mut writer, "A/Renamed C"), a);
        for (from, to) in [("A", "A/Renamed C/A"), ("A", "A/x"), ("A", "a/Renamed C/x")] {
            assert!(
                matches!(writer.rename(from, to), Err(FatWriteError::MoveIntoItself)),
                "{from} -> {to}"
            );
        }
        assert!(matches!(
            writer.rename("A", "B"),
            Err(FatWriteError::AlreadyExists(_))
        ));
        assert!(matches!(
            writer.rename("A", "nowhere/A"),
            Err(FatWriteError::NotFound(_))
        ));
        assert!(matches!(
            writer.rename("nothing", "x"),
            Err(FatWriteError::NotFound(_))
        ));
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        assert_eq!(
            tree(&bytes),
            BTreeMap::from([
                ("A".to_owned(), None),
                ("A/Renamed C".to_owned(), None),
                ("A/Renamed C/file".to_owned(), Some(b"inside".to_vec())),
                ("B".to_owned(), None),
            ])
        );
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
    for preset in [Preset::Floppy1440, Preset::Fat32Small] {
        let built = FatBuilder::new(preset)
            .file("OLD.BIN", &pattern(2000, 6))
            .build();
        let mut writer = open(built.bytes);
        let free = writer.free_clusters();
        let data = pattern(50_000, 7);
        let token = CancelToken::default();
        let mut source = Interrupting {
            data: &data,
            reads: 0,
            after: 10,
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
            matches!(result, Err(FatWriteError::Cancelled)),
            "{result:?}"
        );
        assert_eq!(writer.free_clusters(), free);
        let mut source = Interrupting {
            data: &data,
            reads: 0,
            after: 5,
            token: None,
        };
        let mut options = FileOptions::new(now());
        options.overwrite = true;
        let result = writer.write_file("OLD.BIN", &mut source, None, options, &cancel());
        assert!(
            matches!(result, Err(FatWriteError::Source(_))),
            "{result:?}"
        );
        assert_eq!(writer.free_clusters(), free);
        assert_clean(&mut writer);
        let bytes = bytes_of(writer);
        assert_eq!(
            tree(&bytes),
            BTreeMap::from([("OLD.BIN".to_owned(), Some(pattern(2000, 6)))])
        );
    }
}

#[test]
fn overwriting_replaces_the_data_and_frees_the_old_clusters() {
    let built = FatBuilder::floppy()
        .file("FILE.BIN", &pattern(10_000, 8))
        .fragmented("FILE.BIN")
        .dir("DIR")
        .build();
    let mut writer = open(built.bytes);
    let free = writer.free_clusters();
    assert!(matches!(
        put(&mut writer, "file.bin", b"new"),
        Err(FatWriteError::AlreadyExists(_))
    ));
    let mut options = FileOptions::new(now());
    options.overwrite = true;
    writer
        .write_file("file.bin", &mut &b"new"[..], Some(3), options, &cancel())
        .unwrap();
    assert_eq!(writer.free_clusters(), free + 20 - 1);
    assert!(matches!(
        writer.write_file("dir", &mut &b""[..], Some(0), options, &cancel()),
        Err(FatWriteError::IsADirectory(_))
    ));
    writer
        .write_file("FILE.BIN", &mut &b""[..], Some(0), options, &cancel())
        .unwrap();
    assert_eq!(writer.free_clusters(), free + 20);
    assert_eq!(cluster_of(&mut writer, "FILE.BIN"), 0);
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    assert_eq!(tree(&bytes)["FILE.BIN"], Some(Vec::new()));
}

#[test]
fn removing_checks_the_kind_and_emptiness() {
    let built = FatBuilder::floppy()
        .file("DIR/FILE", b"x")
        .dir("EMPTY")
        .build();
    let mut writer = open(built.bytes);
    assert!(matches!(
        writer.remove_file("DIR"),
        Err(FatWriteError::IsADirectory(_))
    ));
    assert!(matches!(
        writer.remove_dir("DIR/FILE"),
        Err(FatWriteError::NotADirectory(_))
    ));
    assert!(matches!(
        writer.remove_dir("DIR"),
        Err(FatWriteError::DirectoryNotEmpty(_))
    ));
    assert!(matches!(
        writer.remove_file("DIR/FILE/x"),
        Err(FatWriteError::NotADirectory(_))
    ));
    assert!(matches!(
        writer.remove_file("none"),
        Err(FatWriteError::NotFound(_))
    ));
    assert!(matches!(writer.remove_dir(""), Err(FatWriteError::Root)));
    writer.remove_dir("empty").unwrap();
    writer.remove_file("dir/file").unwrap();
    writer.remove_dir("dir").unwrap();
    let usage = assert_clean(&mut writer);
    assert_eq!(usage.used, 0);
    assert!(scan(&bytes_of(writer)).is_empty());
}

#[test]
fn times_and_attributes_are_set() {
    let mut writer = open(empty(Preset::Fat16).bytes);
    writer.create_dir("Folder", now()).unwrap();
    let created = UNIX_EPOCH + Duration::from_millis(1_700_000_001_230);
    let modified = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let mut options = FileOptions::new(created);
    options.modified = Some(modified);
    writer
        .write_file("file.txt", &mut &b"x"[..], Some(1), options, &cancel())
        .unwrap();
    let raw = item(&mut writer, "file.txt").raw;
    assert_eq!(
        dos_local_fields(created),
        (u16_at(&raw, 16), u16_at(&raw, 14), raw[13])
    );
    assert_eq!(raw[13], 123);
    assert_eq!(dos_local_fields(created).0, u16_at(&raw, 18));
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
    let raw = item(&mut writer, "Folder").raw;
    assert_eq!(u16_at(&raw, 18), dos_local_fields(accessed).0);
    assert_eq!(u16_at(&raw, 16), dos_local_fields(modified).0);
    writer.set_attributes("Folder", ATTR_SYSTEM | 0xC0).unwrap();
    writer.set_attributes("file.txt", 0).unwrap();
    assert!(matches!(
        writer.set_attributes("/", 0),
        Err(FatWriteError::Root)
    ));
    let bytes = bytes_of(writer);
    let entries = scan(&bytes);
    assert_eq!(entries["Folder"].attributes, ATTR_SYSTEM | ATTR_DIRECTORY);
    assert_eq!(entries["Folder"].modified, Some(modified));
    assert_eq!(entries["file.txt"].attributes, 0);
    assert_eq!(entries["file.txt"].modified, Some(modified));
}

#[test]
fn depth_and_path_length_are_limited() {
    let limits = Limits {
        max_depth: 3,
        ..Limits::default()
    };
    let mut writer = try_open_with(empty(Preset::Floppy1440).bytes, limits).unwrap();
    writer.create_dir("a", now()).unwrap();
    writer.create_dir("a/b", now()).unwrap();
    writer.create_dir("a/b/c", now()).unwrap();
    assert!(matches!(
        writer.create_dir("a/b/c/d", now()),
        Err(FatWriteError::PathTooDeep(_))
    ));
    put(&mut writer, "a/b/c/file", b"").unwrap();
    writer.create_dir("x", now()).unwrap();
    writer.create_dir("x/y", now()).unwrap();
    // `a/b` holds a folder: below `x/y` it would nest four deep.
    assert!(matches!(
        writer.rename("a/b", "x/y/b"),
        Err(FatWriteError::PathTooDeep(_))
    ));
    writer.rename("a/b/c", "x/y/c").unwrap();
    assert_clean(&mut writer);

    let mut writer = open(empty(Preset::Fat16).bytes);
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
    assert_eq!(path.len(), 16 * 251 - 1);
    assert!(matches!(
        writer.create_dir(&format!("{path}/{}", "m".repeat(81)), now()),
        Err(FatWriteError::PathTooLong(_))
    ));
    let deepest = format!("{path}/{}", "f".repeat(80));
    assert_eq!(deepest.len(), MAX_PATH_BYTES);
    put(&mut writer, &deepest, b"deep").unwrap();
    // Renaming a folder makes every path below it longer.
    assert!(matches!(
        writer.rename(&long, &"o".repeat(255)),
        Err(FatWriteError::PathTooLong(_))
    ));
    writer.rename(&long, "short").unwrap();
    assert_clean(&mut writer);
    assert_eq!(scan(&bytes_of(writer)).len(), 17);
}

fn with_fsinfo(mut built: Built) -> Built {
    let sector = &mut built.bytes[512..1024];
    sector[..4].copy_from_slice(&0x4161_5252_u32.to_le_bytes());
    sector[484..488].copy_from_slice(&0x6141_7272_u32.to_le_bytes());
    sector[488..492].copy_from_slice(&u32::MAX.to_le_bytes());
    sector[492..496].copy_from_slice(&u32::MAX.to_le_bytes());
    sector[508..512].copy_from_slice(&0xAA55_0000_u32.to_le_bytes());
    built
}

#[test]
fn fat32_fsinfo_is_kept_up_to_date() {
    let built = with_fsinfo(
        FatBuilder::new(Preset::Fat32Small)
            .file("A.BIN", &pattern(5000, 9))
            .build(),
    );
    let mut writer = open(built.bytes);
    put(&mut writer, "b.bin", &pattern(3000, 10)).unwrap();
    let free = writer.free_clusters();
    let bytes = bytes_of(writer);
    assert_eq!(u32_at(&bytes, 512 + 488), free);
    let hint = u32_at(&bytes, 512 + 492);
    // The hint is the cluster after the last one taken.
    let b = scan(&bytes)["b.bin"].first_cluster;
    assert_eq!(hint, b + 6);
    let mut writer = open(bytes);
    assert_eq!(writer.next_free, hint);
    writer.remove_file("A.BIN").unwrap();
    let freed = writer.free_clusters();
    assert_eq!(freed, free + 10);
    let bytes = bytes_of(writer);
    assert_eq!(u32_at(&bytes, 512 + 488), freed);
    // Without changes, nothing is written.
    let mut copy = bytes.clone();
    copy[512 + 488..512 + 492].copy_from_slice(&7_u32.to_le_bytes());
    let writer = open(copy.clone());
    assert_eq!(bytes_of(writer), copy);
}

#[test]
fn every_fat_copy_is_written_unless_mirroring_is_off() {
    let built = FatBuilder::floppy().build();
    let (first, second, len) = (built.fats[0], built.fats[1], built.fat_bytes);
    let mut writer = open(built.bytes.clone());
    put(&mut writer, "data", &pattern(5000, 11)).unwrap();
    let bytes = bytes_of(writer);
    assert_eq!(bytes[first..first + len], bytes[second..second + len]);
    assert_ne!(bytes[first..first + len], built.bytes[first..first + len]);
    // FAT32 with only the second FAT in use (and the copies differing).
    let mut built = FatBuilder::new(Preset::Fat32Small).build();
    built.bytes[40..42].copy_from_slice(&0x81_u16.to_le_bytes());
    let (first, second, len) = (built.fats[0], built.fats[1], built.fat_bytes);
    built.bytes[first + 100] = 0x55;
    let mut writer = open(built.bytes.clone());
    put(&mut writer, "data", &pattern(5000, 11)).unwrap();
    let bytes = bytes_of(writer);
    assert_eq!(bytes[first..first + len], built.bytes[first..first + len]);
    assert_ne!(
        bytes[second..second + len],
        built.bytes[second..second + len]
    );
    assert_eq!(tree(&bytes)["data"], Some(pattern(5000, 11)));
}

fn unsafe_reason(bytes: Vec<u8>) -> UnsafeVolume {
    match try_open_with(bytes, Limits::default()) {
        Err(FatWriteError::Unsafe(reason)) => reason,
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("opened"),
    }
}

#[test]
fn unsafe_volumes_are_refused() {
    let sample = || {
        FatBuilder::new(Preset::Fat16)
            .file("ONE.BIN", &pattern(3000, 12))
            .file("TWO.BIN", &pattern(3000, 13))
            .file("DIR/THREE.BIN", &pattern(600, 14))
            .build()
    };
    let mut built = sample();
    let second = built.fats[1];
    built.bytes[second + 40] ^= 1;
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::FatCopiesDiffer);

    let mut built = sample();
    built.set_fat(1, 0x7FFF);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::Dirty);
    let mut built = sample();
    built.set_fat(1, 0xBFFF);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::DiskErrors);
    let mut built = sample();
    built.bytes[0x25] = 1;
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::Dirty);
    let mut built = FatBuilder::new(Preset::Fat32Small).build();
    built.set_fat(1, 0x07FF_FFFF);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::Dirty);

    // Two entries sharing a chain, a chain running into another, loops.
    let mut built = sample();
    let one = built.files["ONE.BIN"];
    built.set_entry_cluster("TWO.BIN", one);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::CrossLinked);
    let mut built = sample();
    let (one, two) = (built.files["ONE.BIN"], built.files["TWO.BIN"]);
    built.set_fat(one + 1, two + 2);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::CrossLinked);
    let mut built = sample();
    let one = built.files["ONE.BIN"];
    built.set_fat(one + 5, one + 2);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::ChainLoop);
    let mut built = sample();
    let dir = built.dirs["DIR"];
    built.set_entry_cluster("ONE.BIN", dir);
    built.set_entry_u32("ONE.BIN", 28, 100);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::CrossLinked);
    // A free cluster in a chain, an invalid value, a short chain.
    let mut built = sample();
    let one = built.files["ONE.BIN"];
    built.set_fat(one + 2, 0);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::InvalidChain);
    let mut built = sample();
    built.set_fat(5000, 1);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::InvalidChain);
    let mut built = sample();
    built.set_entry_u32("ONE.BIN", 28, 6000);
    assert_eq!(unsafe_reason(built.bytes), UnsafeVolume::ChainTooShort);
    // Lost clusters and bad clusters are fine.
    let mut built = sample();
    built.set_fat(6000, built.end());
    built.set_fat(6001, 0xFFF7);
    let mut writer = open(built.bytes);
    let usage = writer.check(&cancel()).unwrap();
    assert_eq!((usage.lost, usage.bad), (1, 1));
}

#[test]
fn cancelled_opening_stops() {
    let token = CancelToken::default();
    token.cancel();
    let bytes = empty(Preset::Fat32).bytes;
    let len = bytes.len() as u64;
    let result = FatWriter::open(
        Cursor::new(bytes),
        Region::whole(len),
        true,
        Limits::default(),
        &token,
    );
    assert!(matches!(result, Err(FatWriteError::Cancelled)));
}

#[test]
fn a_region_of_a_larger_image_is_written_in_place() {
    let volume = FatBuilder::new(Preset::Fat16).build().bytes;
    let mut image = vec![0xAA_u8; 4096];
    image.extend_from_slice(&volume);
    image.extend_from_slice(&[0xBB; 4096]);
    let region = Region {
        offset: 4096,
        len: volume.len() as u64,
    };
    let mut writer = FatWriter::open(
        Cursor::new(image),
        region,
        false,
        Limits::default(),
        &cancel(),
    )
    .unwrap();
    put(&mut writer, "inside.txt", b"inside").unwrap();
    writer.create_dir("folder", now()).unwrap();
    let image = bytes_of(writer);
    assert!(image[..4096].iter().all(|&byte| byte == 0xAA));
    assert!(image[image.len() - 4096..].iter().all(|&byte| byte == 0xBB));
    let inner = &image[4096..image.len() - 4096];
    assert_eq!(tree(inner)["inside.txt"], Some(b"inside".to_vec()));
}

#[test]
fn dos1_floppies_and_names_from_other_tools_are_handled() {
    let built = FatBuilder::new(Preset::Dos1Floppy360)
        .file("Some folder/Long name.txt", b"long")
        .file("CON.TXT", b"device name from another tool")
        .build();
    let mut writer = open(built.bytes);
    put(&mut writer, "Some folder/new.txt", b"new").unwrap();
    // Existing names are matched as they are, even ones new names may not use.
    writer.remove_file("CON.TXT").unwrap();
    assert_clean(&mut writer);
    let bytes = bytes_of(writer);
    assert_eq!(
        tree(&bytes).keys().collect::<Vec<_>>(),
        [
            "Some folder",
            "Some folder/Long name.txt",
            "Some folder/new.txt"
        ]
    );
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
    "Folder with a much longer name than usual",
    "c d",
];

#[derive(Clone, Debug)]
enum Op {
    Mkdir(prop::sample::Index, usize),
    Write(prop::sample::Index, usize, usize, bool),
    Remove(prop::sample::Index),
    Rename(prop::sample::Index, prop::sample::Index, usize),
    Attributes(prop::sample::Index, u8),
}

fn op() -> impl Strategy<Value = Op> {
    let name = 0..NAMES.len();
    prop_oneof![
        (any::<prop::sample::Index>(), name.clone()).prop_map(|(at, name)| Op::Mkdir(at, name)),
        (
            any::<prop::sample::Index>(),
            name.clone(),
            0_usize..4000,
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
        (any::<prop::sample::Index>(), any::<u8>()).prop_map(|(at, bits)| Op::Attributes(at, bits)),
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
/// case, as FAT matches names: [`super::super::same_name`]).
fn sibling(model: &Model, parent: &str, name: &str) -> Option<String> {
    model
        .keys()
        .find(|path| {
            parent_of(path) == parent
                && path
                    .rsplit('/')
                    .next()
                    .is_some_and(|own| super::super::same_name(own, name))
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
fn out_of_room(error: &FatWriteError) -> bool {
    matches!(
        error,
        FatWriteError::NoSpace { .. }
            | FatWriteError::RootDirectoryFull
            | FatWriteError::DirectoryFull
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
                    matches!(result, Err(FatWriteError::AlreadyExists(_))),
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
                        matches!(result, Err(FatWriteError::IsADirectory(_))),
                        "{result:?}"
                    );
                }
                Some(_) if !overwrite => {
                    assert!(
                        matches!(result, Err(FatWriteError::AlreadyExists(_))),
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
                    matches!(result, Err(FatWriteError::DirectoryNotEmpty(_))),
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
                    matches!(result, Err(FatWriteError::MoveIntoItself)),
                    "{result:?}"
                );
            } else if existing.as_ref().is_some_and(|existing| *existing != from) {
                assert!(
                    matches!(result, Err(FatWriteError::AlreadyExists(_))),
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

fn small_volumes() -> [Built; 2] {
    [
        FatBuilder::new(Preset::Floppy720)
            .file("SEED.TXT", b"seed")
            .build(),
        FatBuilder::new(Preset::Fat32Small).dir("SEED").build(),
    ]
}

fn metadata_ranges(built: &Built) -> Vec<(usize, usize)> {
    let mut ranges = vec![(0, 512)];
    for &fat in &built.fats {
        ranges.push((fat, built.fat_bytes.min(4096)));
    }
    ranges.push((
        built.root_start,
        built.data_start - built.root_start + 4 * built.cluster_bytes,
    ));
    ranges
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn random_operations_keep_the_volume_consistent(
        volume in 0_usize..2,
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
        prop_assert_eq!(tree(&bytes), model);
    }

    #[test]
    fn corrupted_volumes_never_panic(
        volume in 0_usize..2,
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..16,
        ),
        ops in prop::collection::vec(op(), 0..8),
    ) {
        let built = FatBuilder::new([Preset::Floppy720, Preset::Fat32Small][volume])
            .file("A long name.txt", &pattern(3000, 1))
            .file("DIR/INNER.BIN", &pattern(700, 2))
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

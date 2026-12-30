use std::fs;
use std::path::{Path, PathBuf};

use super::*;

/// A version 2 record of `original`.
fn record(original: &str) -> Vec<u8> {
    let units: Vec<u16> = original.encode_utf16().chain([0]).collect();
    let mut bytes = 2_u64.to_le_bytes().to_vec();
    bytes.extend(1_u64.to_le_bytes());
    bytes.extend(0_u64.to_le_bytes());
    bytes.extend(u32::try_from(units.len()).unwrap().to_le_bytes());
    bytes.extend(units.into_iter().flat_map(u16::to_le_bytes));
    bytes
}

fn recycle(bin: &Path, name: &str, original: &Path) {
    fs::write(bin.join(format!("$R{name}")), "data").unwrap();
    fs::write(
        bin.join(format!("$I{name}")),
        record(original.to_str().unwrap()),
    )
    .unwrap();
}

struct Place {
    _root: tempfile::TempDir,
    bin: PathBuf,
    folder: PathBuf,
}

fn place() -> Place {
    let root = tempfile::tempdir().unwrap();
    let (bin, folder) = (root.path().join("bin"), root.path().join("files"));
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&folder).unwrap();
    Place {
        _root: root,
        bin,
        folder,
    }
}

#[test]
fn only_data_in_the_users_own_bin_is_looked_up_by_its_record() {
    let sid = "S-1-5-21-1";
    let yes = |id: &str| in_bin(id, sid);
    assert!(yes(r"C:\$Recycle.Bin\S-1-5-21-1\$RAB.txt"));
    assert!(yes(r"d:\$RECYCLE.BIN\s-1-5-21-1\$RAB"));
    // FAT and exFAT.
    assert!(yes(r"E:\$RECYCLE.BIN\$RAB.txt"));
    for id in [
        r"C:\$Recycle.Bin\S-1-5-21-2\$RAB.txt",
        r"C:\$Recycle.Bin\S-1-5-21-1\$IAB.txt",
        r"C:\$Recycle.Bin\$IAB.txt",
        r"C:\$Recycle.Bin\S-1-5-21-1\$RAB\inside",
        r"C:\dir\$Recycle.Bin\S-1-5-21-1\$RAB",
        r"\\server\$Recycle.Bin\S-1-5-21-1\$RAB",
        r"C:\$Recycle.Bin\S-1-5-21-1\$R/../x",
        r"C:\Users\$RAB",
        "",
    ] {
        assert!(!yes(id), "{id}");
    }
}

#[test]
fn the_record_left_behind_goes_only_with_its_data() {
    let place = place();
    let original = place.folder.join("a.txt");
    recycle(&place.bin, "AB.txt", &original);
    recycle(&place.bin, "CD.txt", &original);
    let (data, record) = (place.bin.join("$RAB.txt"), place.bin.join("$IAB.txt"));
    // The data is still there: the record stays.
    Record::of(&data).unwrap().remove_left_over();
    assert!(record.exists());
    // Another record took the name meanwhile.
    let before = Record::of(&data).unwrap();
    fs::remove_file(&data).unwrap();
    fs::write(&record, self::record("C:\\other")).unwrap();
    before.remove_left_over();
    assert!(record.exists());
    Record::of(&data).unwrap().remove_left_over();
    assert!(!record.exists());
    assert!(place.bin.join("$ICD.txt").exists() && place.bin.join("$RCD.txt").exists());
    // Only the record of an item of the bin, and only a plain file.
    assert!(Record::of(&data).is_none());
    assert!(Record::of(&place.bin.join("$ICD.txt")).is_none());
    fs::create_dir(&record).unwrap();
    assert!(Record::of(&data).is_none());
}

#[test]
fn a_record_tells_the_path_and_the_time_of_the_deletion() {
    let place = place();
    let original = place.folder.join("a.txt");
    recycle(&place.bin, "AB.txt", &original);
    assert_eq!(read_item(&place.bin.join("$RAB.txt")), Some((original, -1)));
    assert_eq!(read_item(&place.bin.join("$RCD.txt")), None);
    let mut bytes = record("C:\\a");
    bytes[16..24].copy_from_slice(&(116_444_736_000_000_000_u64 + 70_000_000).to_le_bytes());
    assert_eq!(deletion_time(&bytes), 7);
    assert_eq!(deletion_time(&bytes[..20]), -1);
}

#[test]
fn a_record_gives_the_path_and_damaged_ones_give_nothing() {
    let whole = record("C:\\a\\zażółć.txt");
    assert_eq!(original_path(&whole).as_deref(), Some("C:\\a\\zażółć.txt"));
    let mut old = 1_u64.to_le_bytes().to_vec();
    old.resize(24, 0);
    old.extend("D:\\old".encode_utf16().flat_map(u16::to_le_bytes));
    old.resize(24 + 520, 0);
    assert_eq!(original_path(&old).as_deref(), Some("D:\\old"));
    // Cut anywhere, another version, a length far past the end, no path.
    for length in 0..whole.len() {
        assert_eq!(original_path(&whole[..length]), None, "{length}");
    }
    for damage in [(0, 3), (24, 0xff), (27, 0xff)] {
        let mut bytes = whole.clone();
        bytes[damage.0] = damage.1;
        assert_eq!(original_path(&bytes), None, "{damage:?}");
    }
    assert_eq!(original_path(&record("")), None);
}

#[test]
fn only_what_arrived_is_found_and_only_at_the_exact_path() {
    let place = place();
    let deleted = place.folder.join("a.txt");
    // Deleted before under the same path, and another item with a name alike.
    recycle(&place.bin, "OLD.txt", &deleted);
    let mut watch = Watch::default();
    watch.expect(&place.bin, deleted.clone()).unwrap();
    recycle(&place.bin, "NEW.txt", &deleted);
    recycle(&place.bin, "OTHER.txt", &place.folder.join("A.txt"));

    assert_eq!(
        watch.arrived(),
        Arrived::Items(vec![(deleted, place.bin.join("$RNEW.txt"))])
    );
    assert!(watch.was_there(&place.bin.join("$ROLD.txt")));
    assert!(!watch.was_there(&place.bin.join("$RNEW.txt")));
}

#[test]
fn what_cannot_be_told_is_unclear() {
    // A new record that cannot be read.
    let damaged = place();
    let path = damaged.folder.join("a");
    let mut watch = Watch::default();
    watch.expect(&damaged.bin, path).unwrap();
    fs::write(damaged.bin.join("$IBAD"), "not a record").unwrap();
    assert_eq!(watch.arrived(), Arrived::Unclear);

    // A path that is gone without a record.
    let lost = place();
    let mut watch = Watch::default();
    watch.expect(&lost.bin, lost.folder.join("gone")).unwrap();
    assert_eq!(watch.arrived(), Arrived::Unclear);

    // A record without its data.
    let half = place();
    let path = half.folder.join("a");
    let mut watch = Watch::default();
    watch.expect(&half.bin, path.clone()).unwrap();
    fs::write(half.bin.join("$IHALF"), record(path.to_str().unwrap())).unwrap();
    assert_eq!(watch.arrived(), Arrived::Unclear);
}

#[test]
fn what_stayed_and_what_two_items_claim_is_not_recorded() {
    let place = place();
    let (stayed, twice) = (place.folder.join("stayed"), place.folder.join("twice"));
    fs::write(&stayed, "").unwrap();
    let mut watch = Watch::default();
    watch.expect(&place.bin, stayed).unwrap();
    watch.expect(&place.bin, twice.clone()).unwrap();
    recycle(&place.bin, "ONE", &twice);
    recycle(&place.bin, "TWO", &twice);
    assert_eq!(watch.arrived(), Arrived::Items(Vec::new()));
}

#[test]
fn a_bin_that_is_not_there_yet_is_empty() {
    let place = place();
    let bin = place.bin.join("S-1-5-21-1");
    let path = place.folder.join("a");
    let mut watch = Watch::default();
    watch.expect(&bin, path.clone()).unwrap();
    fs::create_dir(&bin).unwrap();
    recycle(&bin, "A", &path);
    assert_eq!(
        watch.arrived(),
        Arrived::Items(vec![(path, bin.join("$RA"))])
    );
}

/// The items of a scan of `bin`, by the name of their data, and how it ended.
fn scanned(bin: &Path) -> (Vec<(String, PathBuf, u64)>, Scanned) {
    let mut items = Vec::new();
    let ended = scan(bin, &CancelToken::default(), &mut |found| {
        items.extend(found.into_iter().map(|found| {
            // The records made here hold no time.
            assert_eq!(found.deleted, -1);
            let name = found.data.file_name().unwrap().to_str().unwrap();
            (name.to_owned(), found.original, found.metadata.len())
        }));
    })
    .unwrap();
    items.sort();
    (items, ended)
}

#[test]
fn a_bin_gives_the_items_that_have_a_record_and_data() {
    let place = place();
    let (one, two) = (place.folder.join("one"), place.folder.join("zażółć"));
    recycle(&place.bin, "ONE", &one);
    recycle(&place.bin, "TWO.txt", &two);
    // Data without a record, a record without data and other files.
    fs::write(place.bin.join("$RLONE"), "x").unwrap();
    fs::write(place.bin.join("$IGONE"), record("C:\\gone")).unwrap();
    fs::write(place.bin.join("desktop.ini"), "x").unwrap();
    let size = |name: &str| fs::metadata(place.bin.join(name)).unwrap().len();

    assert_eq!(
        scanned(&place.bin),
        (
            vec![
                ("$RONE".to_owned(), one, size("$RONE")),
                ("$RTWO.txt".to_owned(), two, size("$RTWO.txt")),
            ],
            Scanned::Complete
        )
    );
    assert_eq!(
        scanned(&place.bin.join("none")),
        (Vec::new(), Scanned::Complete)
    );
}

#[test]
fn a_damaged_record_is_told_and_the_others_are_listed() {
    let place = place();
    let good = place.folder.join("good");
    recycle(&place.bin, "GOOD", &good);
    let long = [
        record("C:\\a"),
        vec![0; usize::try_from(RECORD_LIMIT).unwrap()],
    ]
    .concat();
    let mut huge_length = record("C:\\a");
    huge_length[24..28].fill(0xff);
    for (name, bytes) in [("EMPTY", Vec::new()), ("LENGTH", huge_length)] {
        fs::write(place.bin.join(format!("$R{name}")), "x").unwrap();
        fs::write(place.bin.join(format!("$I{name}")), bytes).unwrap();
        let (items, ended) = scanned(&place.bin);
        assert_eq!((items.len(), ended), (1, Scanned::Unclear), "{name}");
        fs::remove_file(place.bin.join(format!("$R{name}"))).unwrap();
    }
    // Only the start of an oversized record is read.
    fs::write(place.bin.join("$RBIG"), "x").unwrap();
    fs::write(place.bin.join("$IBIG"), long).unwrap();
    assert_eq!(scanned(&place.bin).1, Scanned::Complete);
}

#[test]
fn a_full_bin_comes_in_batches_and_can_be_stopped() {
    let place = place();
    for n in 0..=FIRST_BATCH + BATCH {
        recycle(
            &place.bin,
            &n.to_string(),
            &place.folder.join(n.to_string()),
        );
    }
    let mut sizes = Vec::new();
    let ended = scan(&place.bin, &CancelToken::default(), &mut |found| {
        sizes.push(found.len());
    });
    assert_eq!(ended.unwrap(), Scanned::Complete);
    assert_eq!(sizes, [FIRST_BATCH, BATCH, 1]);

    let cancel = CancelToken::default();
    let mut batches = 0;
    let ended = scan(&place.bin, &cancel, &mut |_| {
        batches += 1;
        cancel.cancel();
    });
    assert_eq!(ended.unwrap(), Scanned::Cancelled);
    assert_eq!(batches, 1);
}

#[test]
fn every_volume_is_looked_at_once_however_it_is_named() {
    let names = [
        r"\??\Volume{AB-1}",
        // The same volume in a key of Explorer, and mounted twice.
        "{ab-1}",
        r"\??\Volume{ab-1}",
        "{cd-2}",
        r"\DosDevices\C:",
        r"#{ef-3}",
        "CPC",
        "##server#share",
        r"{..\..}",
    ];
    assert_eq!(
        volume_paths(names.iter().map(ToString::to_string))
            .into_iter()
            .collect::<Vec<_>>(),
        [
            PathBuf::from(r"\\?\Volume{ab-1}\"),
            PathBuf::from(r"\\?\Volume{cd-2}\")
        ]
    );
}

#[test]
fn a_bin_counts_only_with_an_item_that_was_not_read() {
    let place = place();
    let listed = HashSet::from(["$rread.txt".to_owned()]);
    let has = |bin: &Path| has_unlisted_items(bin, &listed);
    assert!(!has(&place.bin.join("none")));
    // A record without data, data without a record and another file.
    fs::write(place.bin.join("$IONE"), "x").unwrap();
    fs::write(place.bin.join("$RTWO"), "x").unwrap();
    fs::write(place.bin.join("desktop.ini"), "x").unwrap();
    assert!(!has(&place.bin));
    // The bin of a drive that was read.
    recycle(&place.bin, "Read.txt", &place.folder.join("a"));
    assert!(!has(&place.bin));
    fs::remove_file(place.bin.join("$RRead.txt")).unwrap();
    recycle(&place.bin, "OTHER", &place.folder.join("b"));
    assert!(has(&place.bin));
}

#[test]
fn a_folder_on_a_server_is_told_from_the_others() {
    let variable = |name: &str| match name {
        "HOMESHARE" => Some(r"\\server\home".to_owned()),
        "USERPROFILE" => Some(r"C:\Users\me".to_owned()),
        _ => None,
    };
    for path in [
        r"\\server\share\Documents",
        r"%HOMESHARE%\Desktop",
        r"\\?\UNC\server\share",
    ] {
        assert!(on_server(path, variable), "{path}");
    }
    for path in [
        r"%USERPROFILE%\Desktop",
        r"%UNSET%\Desktop",
        r"D:\Documents",
        r"\\?\C:\Documents",
        "",
    ] {
        assert!(!on_server(path, variable), "{path}");
    }
}

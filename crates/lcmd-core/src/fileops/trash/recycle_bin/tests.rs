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
    for id in [
        r"C:\$Recycle.Bin\S-1-5-21-2\$RAB.txt",
        r"C:\$Recycle.Bin\S-1-5-21-1\$IAB.txt",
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

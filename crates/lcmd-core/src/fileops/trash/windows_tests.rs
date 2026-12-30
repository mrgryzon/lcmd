//! The Recycle Bin of the user who runs the tests; only items made here are
//! touched.

use std::fs;

use super::{SystemTrash, TrashBackend, TrashItem};

/// Moves a new file named after `what` to the Recycle Bin and finds it there.
fn recycled(dir: &std::path::Path, what: &str, modified: std::time::SystemTime) -> TrashItem {
    let name = format!("lcmd-{what}-{}.txt", std::process::id());
    let file = dir.join(&name);
    fs::write(&file, "data").unwrap();
    let handle = fs::File::options().write(true).open(&file).unwrap();
    handle.set_modified(modified).unwrap();
    drop(handle);
    trash::delete(&file).unwrap();
    SystemTrash
        .list()
        .unwrap()
        .into_iter()
        .find(|item| item.name.to_str() == Some(name.as_str()))
        .expect("the file is in the Recycle Bin")
}

/// A junction is listed as a link, so that Enter says to take it out first.
#[test]
fn a_recycled_junction_is_listed_as_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inside.txt"), "data").unwrap();
    let name = format!("lcmd-junction-{}", std::process::id());
    let junction = dir.path().join(&name);
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    trash::delete(&junction).unwrap();
    let item = SystemTrash
        .list()
        .unwrap()
        .into_iter()
        .find(|item| item.name.to_str() == Some(name.as_str()))
        .expect("the junction is in the Recycle Bin");
    SystemTrash.purge(&item).unwrap();

    assert!(item.link.is_some(), "not listed as a link: {}", item.id);
    assert!(!item.is_dir);
    assert!(target.join("inside.txt").exists());
}

/// The shell takes only the data out of the bin.
#[test]
fn restoring_and_deleting_leave_no_record_behind() {
    let dir = tempfile::tempdir().unwrap();
    let now = std::time::SystemTime::now();
    let restored = recycled(dir.path(), "record-restored", now);
    let deleted = recycled(dir.path(), "record-deleted", now);
    let kept = recycled(dir.path(), "record-kept", now);
    let record = |item: &TrashItem| {
        let data = std::path::Path::new(&item.id);
        let name = data.file_name().unwrap().to_str().unwrap();
        data.with_file_name(name.replacen("$R", "$I", 1))
    };
    assert!(record(&restored).is_file() && record(&deleted).is_file());

    SystemTrash
        .restore(&restored, &restored.original_path)
        .unwrap();
    SystemTrash.purge(&deleted).unwrap();

    assert!(restored.original_path.is_file());
    assert!(!record(&restored).exists(), "{}", restored.id);
    assert!(!record(&deleted).exists(), "{}", deleted.id);
    assert!(record(&kept).is_file());
    SystemTrash.purge(&kept).unwrap();
}

/// "Rename" of the question about a taken name, and "Overwrite if newer".
#[test]
fn a_recycled_item_has_its_own_time_and_comes_back_under_another_name() {
    let dir = tempfile::tempdir().unwrap();
    let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_001);
    let item = recycled(dir.path(), "own-time", modified);
    let own = SystemTrash.own_entry(&item);
    let folder = dir.path().join("other");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("taken.txt"), "mine").unwrap();
    let taken = SystemTrash.restore(&item, &folder.join("taken.txt"));
    let destination = folder.join("back.txt");
    let restored = SystemTrash.restore(&item, &destination);
    if restored.is_err() {
        let _ = SystemTrash.purge(&item);
    }

    assert_eq!(own.and_then(|own| own.modified), Some(modified));
    assert!(taken.is_err());
    assert_eq!(
        fs::read_to_string(folder.join("taken.txt")).unwrap(),
        "mine"
    );
    restored.unwrap();
    assert_eq!(fs::read_to_string(&destination).unwrap(), "data");
    let metadata = fs::metadata(&destination).unwrap();
    assert_eq!(metadata.modified().unwrap(), modified);
}

/// A lookup reads the item's own record: it has to say what the listing says.
#[test]
fn a_recycled_item_is_found_by_its_id_until_it_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let item = recycled(dir.path(), "find", std::time::SystemTime::now());

    let found = SystemTrash.find(&item.id);
    SystemTrash.purge(&item).unwrap();

    assert!(!SystemTrash.lists_to_find());
    assert_eq!(found.unwrap().as_ref(), Some(&item));
    assert_eq!(SystemTrash.find(&item.id).unwrap(), None);
}

/// What the records say has to be what the listing names, or the delete could
/// not be undone.
#[test]
fn what_arrived_has_the_ids_of_the_listing() {
    let dir = tempfile::tempdir().unwrap();
    let name = format!("lcmd-watch-{}.txt", std::process::id());
    let file = dir.path().join(&name);
    // The same path recycled before.
    fs::write(&file, "old").unwrap();
    trash::delete(&file).unwrap();
    let older = SystemTrash
        .list()
        .unwrap()
        .into_iter()
        .find(|item| item.name.to_str() == Some(name.as_str()))
        .unwrap();
    let folder = dir
        .path()
        .join(format!("lcmd-watch-dir-{}", std::process::id()));
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("inside"), "x").unwrap();
    fs::write(&file, "new").unwrap();

    let arrivals = SystemTrash.watch(&[file.clone(), folder.clone()]).unwrap();
    trash::delete_all([&file, &folder]).unwrap();
    let mut arrived = arrivals();
    arrived.sort_by_key(|(original, _)| original.file_name().map(std::ffi::OsStr::to_owned));

    let real = dir.path().canonicalize().unwrap();
    let listed: Vec<TrashItem> = SystemTrash
        .list()
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.id != older.id
                && item
                    .original_path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("lcmd-watch"))
        })
        .collect();
    let ids: Vec<_> = arrived.iter().map(|(_, at)| at.clone()).collect();
    for item in listed.iter().chain([&older]) {
        SystemTrash.purge(item).unwrap();
    }

    assert_eq!(arrived.len(), 2, "{arrived:?}");
    for item in &listed {
        assert!(
            ids.contains(&super::item_location(&item.id, &[])),
            "{} not in {ids:?} ({real:?})",
            item.id
        );
    }
    assert!(!ids.contains(&super::item_location(&older.id, &[])));
}

/// The listing is read from the records: it has to say what the shell says
/// about the same items.
#[test]
fn the_listing_from_the_records_says_what_the_shell_says() {
    let dir = tempfile::tempdir().unwrap();
    let mark = format!("lcmd-records-{}", std::process::id());
    let file = dir.path().join(format!("{mark}-zażółć 日本.txt"));
    let empty = dir.path().join(format!("{mark}-empty"));
    let zip = dir.path().join(format!("{mark}.zip"));
    let folder = dir.path().join(format!("{mark}-folder"));
    fs::write(&file, "data").unwrap();
    fs::write(&empty, "").unwrap();
    fs::write(&zip, "not read").unwrap();
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("inside"), "x").unwrap();
    trash::delete_all([&file, &empty, &zip, &folder]).unwrap();

    let mine = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with(&mark);
    let mut listed: Vec<TrashItem> = SystemTrash
        .list()
        .unwrap()
        .into_iter()
        .filter(|item| mine(&item.name))
        .collect();
    let mut shell: Vec<trash::TrashItem> = trash::os_limited::list()
        .unwrap()
        .into_iter()
        .filter(|item| mine(&item.name))
        .collect();
    let found: Vec<_> = listed
        .iter()
        .map(|item| SystemTrash.find(&item.id).unwrap())
        .collect();
    for item in &listed {
        SystemTrash.purge(item).unwrap();
    }

    listed.sort_by(|a, b| a.id.cmp(&b.id));
    shell.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(listed.len(), 4, "{listed:?}");
    assert_eq!(shell.len(), 4, "{shell:?}");
    for (item, shell) in listed.iter().zip(&shell) {
        assert_eq!(item.id.as_str(), shell.id.to_str().unwrap());
        assert_eq!(item.name, shell.name);
        assert_eq!(item.original_path, shell.original_path());
        assert_eq!(
            item.deleted
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|time| time.as_secs()),
            u64::try_from(shell.time_deleted).ok()
        );
        let name = item.name.to_string_lossy();
        let expected = match () {
            () if name.ends_with("-folder") => (true, None),
            () if name.ends_with("-empty") => (false, Some(0)),
            () if name.ends_with(".zip") => (false, Some(8)),
            () => (false, Some(4)),
        };
        assert_eq!((item.is_dir, item.size), expected, "{name}");
    }
    assert_eq!(found.into_iter().flatten().count(), 4);
}

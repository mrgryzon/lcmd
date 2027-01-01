//! Synchronizing on NTFS, which ignores the case of names and keeps the
//! hidden attribute of files.
#![cfg(windows)]

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lcmd_core::{
    BasicPlatform, CancelToken, DiffItem, JobEvent, JobManager, JobState, Location, Mask, Outcome,
    SyncAction, SyncOptions, SyncRun, VfsRegistry, compare, plan_sync,
};

const HIDDEN: u32 = 0x2;

fn attrib(flags: &str, path: &Path) {
    let status = Command::new("attrib")
        .arg(flags)
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

fn compared(registry: &VfsRegistry, left: &Location, right: &Location) -> Vec<DiffItem> {
    compare(
        registry,
        left,
        right,
        &SyncOptions::default(),
        &CancelToken::default(),
    )
    .unwrap()
}

fn synchronize(registry: &Arc<VfsRegistry>, items: &[DiffItem], roots: (Location, Location)) {
    synchronize_with(registry, items, roots, &SyncOptions::default());
}

fn synchronize_with(
    registry: &Arc<VfsRegistry>,
    items: &[DiffItem],
    roots: (Location, Location),
    options: &SyncOptions,
) {
    let steps = plan_sync(items, &roots.0, &roots.1, options).unwrap();
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    manager.submit(SyncRun::new(steps, roots, items.len() as u64, 0));
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return assert_eq!(outcome, Outcome::Ok),
            JobEvent::Question { question, .. } => panic!("{question:?}"),
            _ => {}
        }
    }
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_copied_pair_takes_the_source_spelling_and_keeps_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let (left, right) = (dir.path().join("left"), dir.path().join("right"));
    fs::create_dir_all(left.join("Dir")).unwrap();
    fs::create_dir_all(right.join("dir")).unwrap();
    fs::write(left.join("Dir").join("Case.txt"), "from the left").unwrap();
    fs::write(right.join("dir").join("case.TXT"), "right").unwrap();
    // Older, so that the left one is copied over it.
    fs::File::options()
        .write(true)
        .open(right.join("dir").join("case.TXT"))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_hours(1))
        .unwrap();
    fs::write(left.join("secret.txt"), "hidden one").unwrap();
    attrib("+h", &left.join("secret.txt"));
    let registry = Arc::new(VfsRegistry::default());
    let roots = (Location::local(&left), Location::local(&right));
    // Twice: the second run writes over a hidden file.
    for text in ["hidden one", "hidden two, changed"] {
        attrib("-h", &left.join("secret.txt"));
        fs::write(left.join("secret.txt"), text).unwrap();
        attrib("+h", &left.join("secret.txt"));
        let mut items = compared(&registry, &roots.0, &roots.1);
        assert_eq!(items.len(), 3, "{items:?}");
        for item in &mut items {
            if item.left.as_ref().is_some_and(|entry| !entry.is_dir()) {
                item.action = SyncAction::CopyToRight;
            }
        }
        synchronize(&registry, &items, roots.clone());
        assert_eq!(names(&right), ["dir", "secret.txt"]);
        assert_eq!(names(&right.join("dir")), ["Case.txt"]);
        assert_eq!(
            fs::read_to_string(right.join("dir").join("Case.txt")).unwrap(),
            "from the left"
        );
        assert_eq!(fs::read_to_string(right.join("secret.txt")).unwrap(), text);
        let attributes = fs::metadata(right.join("secret.txt")).unwrap();
        assert_ne!(attributes.file_attributes() & HIDDEN, 0);
    }
    // The folder was not copied; chosen, it is only renamed.
    let mut items = compared(&registry, &roots.0, &roots.1);
    for item in &mut items {
        if item.rel_path == Path::new("Dir") {
            item.action = SyncAction::CopyToRight;
            assert!(item.only_renames());
        }
    }
    synchronize(&registry, &items, roots);
    assert_eq!(names(&right), ["Dir", "secret.txt"]);
}

fn attributes(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().file_attributes()
}

const READ_ONLY: u32 = 0x1;

/// The second run writes over, deletes and replaces what the first made
/// read-only. Set `TMP` to a FAT32 or exFAT drive to check those too: there
/// Windows refuses to delete a read-only file.
#[test]
fn read_only_files_are_written_over_deleted_and_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (left, right) = (dir.path().join("left"), dir.path().join("right"));
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    for name in ["changed.txt", "gone.txt", "kind"] {
        fs::write(left.join(name), "first").unwrap();
        attrib("+r", &left.join(name));
    }
    let registry = Arc::new(VfsRegistry::default());
    let roots = (Location::local(&left), Location::local(&right));
    let items = compared(&registry, &roots.0, &roots.1);
    synchronize(&registry, &items, roots.clone());

    attrib("-r", &left.join("changed.txt"));
    fs::write(left.join("changed.txt"), "second, longer").unwrap();
    attrib("+r", &left.join("changed.txt"));
    attrib("-r", &left.join("gone.txt"));
    fs::remove_file(left.join("gone.txt")).unwrap();
    attrib("-r", &left.join("kind"));
    fs::remove_file(left.join("kind")).unwrap();
    fs::create_dir(left.join("kind")).unwrap();
    fs::write(left.join("kind").join("inside"), "new").unwrap();
    let mut items = compared(&registry, &roots.0, &roots.1);
    for item in &mut items {
        item.action = match item.rel_path.to_str().unwrap() {
            "gone.txt" => SyncAction::DeleteRight,
            "changed.txt" | "kind" => SyncAction::CopyToRight,
            _ => item.action,
        };
    }
    synchronize(&registry, &items, roots);
    assert_eq!(names(&right), ["changed.txt", "kind"]);
    assert_eq!(
        fs::read_to_string(right.join("changed.txt")).unwrap(),
        "second, longer"
    );
    assert_eq!(names(&right.join("kind")), ["inside"]);
    assert_eq!(attributes(&right.join("changed.txt")) & READ_ONLY, 0);
    // Left writable, so that the temporary folder can be removed.
    attrib("-r", &left.join("changed.txt"));
}

/// Folders copied whole, made empty and made for items copied one by one.
#[test]
fn new_folders_keep_the_hidden_attribute() {
    for mask in [None, Some("*.txt")] {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = (dir.path().join("left"), dir.path().join("right"));
        fs::create_dir_all(left.join("full")).unwrap();
        fs::create_dir_all(left.join("empty")).unwrap();
        fs::create_dir_all(&right).unwrap();
        fs::write(left.join("full").join("a.txt"), "a").unwrap();
        attrib("+h", &left.join("full"));
        attrib("+h", &left.join("empty"));
        let registry = Arc::new(VfsRegistry::default());
        let roots = (Location::local(&left), Location::local(&right));
        let options = SyncOptions {
            masks: mask.map(|mask| Mask::parse(mask).unwrap()),
            ..SyncOptions::default()
        };
        let items = compare(
            &registry,
            &roots.0,
            &roots.1,
            &options,
            &CancelToken::default(),
        )
        .unwrap();
        synchronize_with(&registry, &items, roots, &options);
        for name in ["full", "empty"] {
            assert_ne!(attributes(&right.join(name)) & HIDDEN, 0, "{name} {mask:?}");
        }
    }
}

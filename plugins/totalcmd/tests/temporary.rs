//! What is left in the folder for temporary files.

#[allow(dead_code)]
mod support;

use std::path::PathBuf;
use std::process::Command;

use serde_json::json;
use support::{World, at, wait_until};

fn folders() -> Vec<PathBuf> {
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("lcmd-totalcmd-")
        })
        .collect()
}

/// Set in the process that has a folder for temporary files of its own.
const OWN: &str = "LCMD_TOTALCMD_TEST_OWN_FOLDER";

/// Every running adapter uses the common folder, also those of other tests, so this
/// one starts itself again with another.
#[test]
fn the_private_folder_is_removed_also_after_a_crash() {
    if std::env::var_os(OWN).is_some() {
        return look_at_folders();
    }
    let own = lcmd_vfs::temp::dir("lcmd-tmp").unwrap();
    let mut again = Command::new(std::env::current_exe().unwrap());
    again.args([
        "--exact",
        "the_private_folder_is_removed_also_after_a_crash",
    ]);
    again.arg("--nocapture").env(OWN, "1");
    for name in ["TMPDIR", "TMP", "TEMP"] {
        again.env(name, own.path());
    }
    assert!(again.status().unwrap().success());
}

fn look_at_folders() {
    let world = World::new("wide");
    let archive = world.archive(
        "a.tcx",
        &[
            json!({ "name": "good", "text": "text" }),
            json!({ "name": "crash", "text": "x", "do": "crash" }),
        ],
    );
    assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
    let first = folders();
    assert_eq!(first.len(), 1);
    // Soon there is nothing in it but the lock.
    wait_until(|| std::fs::read_dir(&first[0]).unwrap().count() == 1);

    assert!(world.read(&at(&archive, "crash")).is_err());
    // The end of its answers can be seen before the crashed process has let go of the
    // lock; a process started in between rightly leaves the folder to a later one.
    wait_until(|| {
        std::fs::File::open(first[0].join("lock")).is_ok_and(|lock| lock.try_lock().is_ok())
    });
    assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
    let second = folders();
    assert_eq!(second.len(), 1);
    assert_ne!(first, second);

    drop(world);
    assert_eq!(folders(), Vec::<PathBuf>::new());
}

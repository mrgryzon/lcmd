//! A pasted text or image saved as a new file on a full disk, without
//! permission, with a write error and with a process that ends in the middle:
//! the whole file or none, and nothing that was there is touched.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nix::libc::{EACCES, EIO, ENOSPC};

use super::create_new_file;
use crate::fileops::fault::{Action, Point, arm, hits};

const POINTS: [Point; 4] = [Point::Create, Point::Write, Point::Sync, Point::Rename];

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_new_file_that_cannot_be_written_leaves_nothing() {
    for point in POINTS {
        for errno in [ENOSPC, EACCES, EIO] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("other"), "kept").unwrap();
            let fault = arm(dir.path(), point, 1, Action::Fail(errno));
            let error = create_new_file(dir.path(), "new", b"data").unwrap_err();
            assert_eq!(hits(&fault), 1);
            assert_eq!(error.raw_os_error(), Some(errno), "{point:?}");
            assert_eq!(names(dir.path()), ["other"], "{point:?}, error {errno}");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let chmod = |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
    chmod(0o500);
    let result = create_new_file(dir.path(), "new", b"data");
    chmod(0o700);
    assert_eq!(
        result.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(names(dir.path()), [""; 0]);
}

const CHILD: &str = "LCMD_NEW_FILE_CHILD";

/// Killed before the file takes its name: does nothing unless started by
/// [`the_next_start_removes_what_a_killed_new_file_left`].
#[test]
fn killed_child() {
    let Ok(root) = std::env::var(CHILD) else {
        return;
    };
    let root = Path::new(&root);
    let run_info = crate::diagnostics::run::RunInfo::current();
    let notes = root.join("notes");
    crate::unfinished::start(notes.clone(), &run_info);
    let written = notes.join(format!("{}.notes", run_info.id));
    let folder = root.join("folder");
    let _kill = arm(
        &folder,
        Point::Rename,
        1,
        Action::Call(Arc::new(move |_| {
            while !fs::read_to_string(&written).is_ok_and(|text| text.contains("\"part\"")) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ =
                nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGKILL);
        })),
    );
    let _ = create_new_file(&folder, "new", b"data");
}

#[test]
fn the_next_start_removes_what_a_killed_new_file_left() {
    let name = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name])
        .env(CHILD, dir.path())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(9), "{status}");
    assert!(!folder.join("new").exists());
    assert_eq!(names(&folder).len(), 1);
    let found = crate::unfinished::sweep(&dir.path().join("notes"), "0-0-0");
    assert_eq!(found.removed.len(), 1, "{found:?}");
    assert_eq!(names(&folder), [""; 0]);
}

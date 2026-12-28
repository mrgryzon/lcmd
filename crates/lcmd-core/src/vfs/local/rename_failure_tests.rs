//! A rename that only changes the case of a name on a drive that ignores case
//! goes through a temporary name: what a failure or the end of the process
//! between the steps leaves.

use std::fs;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;

use super::rename_to;

/// A rename of such a drive: one that only changes the case does nothing and
/// reports success, and the `fail`-th of the others fails.
fn drive(fail: &[usize], errno: i32) -> impl Fn(&Path, &Path) -> io::Result<()> {
    let count = std::cell::Cell::new(0);
    let fail = fail.to_vec();
    move |from: &Path, to: &Path| {
        count.set(count.get() + 1);
        if fail.contains(&count.get()) {
            return Err(io::Error::from_raw_os_error(errno));
        }
        let lower = |path: &Path| path.to_string_lossy().to_lowercase();
        if lower(from) == lower(to) {
            return Ok(());
        }
        fs::rename(from, to)
    }
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_case_only_rename_that_fails_keeps_the_old_name() {
    for fail in 1..=3 {
        for errno in [nix::libc::ENOSPC, nix::libc::EACCES, nix::libc::EIO] {
            let dir = tempfile::tempdir().unwrap();
            let (from, to) = (dir.path().join("name"), dir.path().join("Name"));
            fs::write(&from, "data").unwrap();
            let error = rename_to(&from, &to, drive(&[fail], errno)).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(errno), "step {fail}");
            assert_eq!(names(dir.path()), ["name"], "step {fail}");
        }
    }
}

/// The name cannot be given back either: the error says where the file is.
#[test]
fn a_file_left_under_the_temporary_name_is_named_in_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (dir.path().join("name"), dir.path().join("Name"));
    fs::write(&from, "data").unwrap();
    let error = rename_to(&from, &to, drive(&[3, 4], nix::libc::EIO)).unwrap_err();
    let left = names(dir.path());
    assert_eq!(left.len(), 1);
    assert!(left[0].starts_with(".lcmd-rename-"), "{left:?}");
    assert!(error.to_string().contains(&left[0]), "{error}");
    assert_eq!(
        fs::read_to_string(dir.path().join(&left[0])).unwrap(),
        "data"
    );
}

const CHILD: &str = "LCMD_CASE_RENAME_CHILD";

/// Killed between the two steps: does nothing unless started by
/// [`the_next_start_gives_the_name_back`].
#[test]
fn killed_child() {
    let Ok(root) = std::env::var(CHILD) else {
        return;
    };
    let root = Path::new(&root);
    let run_info = crate::diagnostics::run::RunInfo::current();
    crate::unfinished::start(root.join("notes"), &run_info);
    let folder = root.join("folder");
    let count = std::cell::Cell::new(0);
    let rename = drive(&[], 0);
    let _ = rename_to(&folder.join("name"), &folder.join("Name"), |from, to| {
        count.set(count.get() + 1);
        if count.get() == 3 {
            let _ =
                nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGKILL);
        }
        rename(from, to)
    });
}

#[test]
fn the_next_start_gives_the_name_back() {
    let name = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("folder")).unwrap();
    fs::write(dir.path().join("folder/name"), "data").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name])
        .env(CHILD, dir.path())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(9), "{status}");
    let found = crate::unfinished::sweep(&dir.path().join("notes"), "0-0-0");
    assert_eq!(found.restored.len(), 1, "{found:?}");
    assert_eq!(names(&dir.path().join("folder")), ["name"]);
}

//! A move within one file system that cannot rename copies nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::Move;
use crate::jobs::{ConflictPolicy, JobEvent, JobManager, JobQuestion, JobState, Outcome};
use crate::{Answer, Location, VfsRegistry};

/// Runs `job`, answers each error question with what `answer` says and returns
/// the number of questions and the outcome.
fn run(job: Move, mut answer: impl FnMut() -> Answer) -> (usize, Outcome) {
    let manager = JobManager::with_services(
        1,
        Arc::new(VfsRegistry::default()),
        Arc::new(crate::BasicPlatform),
    );
    let events = manager.subscribe();
    let id = manager.submit(job);
    let mut asked = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { .. },
                reply,
            } if event_id == id => {
                asked += 1;
                reply.send(answer()).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (asked, outcome),
            _ => {}
        }
    }
}

/// F2 of `from` to `to`.
fn renaming(from: &Path, to: &Path) -> Move {
    let mut job = Move::new(vec![Location::local(from)], Location::local(to));
    job.options.copy_options.exact_destination = true;
    job
}

/// `top/a` with a file and a subfolder with a file.
fn tree() -> (tempfile::TempDir, PathBuf) {
    let top = tempfile::tempdir().unwrap();
    let a = top.path().join("a");
    std::fs::create_dir_all(a.join("sub")).unwrap();
    std::fs::write(a.join("one"), "1").unwrap();
    std::fs::write(a.join("sub").join("two"), "2").unwrap();
    (top, a)
}

fn untouched(a: &Path) {
    assert_eq!(std::fs::read(a.join("one")).unwrap(), b"1");
    assert_eq!(std::fs::read(a.join("sub").join("two")).unwrap(), b"2");
}

#[cfg(unix)]
#[test]
fn a_rename_without_the_right_copies_nothing() {
    use std::os::unix::fs::PermissionsExt as _;

    let (top, a) = tree();
    let locked = top.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    let held = locked.join("a");
    std::fs::rename(&a, &held).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Out of a folder that may not be changed into one that may: a copy would
    // work and leave both.
    let to = top.path().join("b");
    let (asked, outcome) = run(renaming(&held, &to), || Answer::Skip);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(asked, 1);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert!(!to.exists());
    untouched(&held);
}

/// A program with its current folder in `folder`, until it is dropped.
#[cfg(windows)]
struct Holder(std::process::Child);

#[cfg(windows)]
impl Holder {
    fn in_folder(folder: &Path) -> Self {
        use std::io::BufRead as _;

        let mut child = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg("Write-Host ready; Start-Sleep 300")
            .current_dir(folder)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("start powershell");
        let stdout = child.stdout.take().expect("stdout");
        let mut line = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read");
        Self(child)
    }
}

#[cfg(windows)]
impl Drop for Holder {
    fn drop(&mut self) {
        // Only the process this test started.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(windows)]
#[test]
fn renaming_a_folder_in_use_copies_nothing() {
    let (top, a) = tree();
    let holder = Holder::in_folder(&a.join("sub"));
    let to = top.path().join("b");
    let (asked, outcome) = run(renaming(&a, &to), || Answer::Skip);
    drop(holder);
    assert_eq!(asked, 1);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert!(!to.exists());
    untouched(&a);
}

#[cfg(windows)]
#[test]
fn retry_renames_once_the_program_has_let_go() {
    let (top, a) = tree();
    let mut holder = Some(Holder::in_folder(&a.join("sub")));
    let to = top.path().join("b");
    let (asked, outcome) = run(renaming(&a, &to), || {
        holder.take();
        Answer::Retry
    });
    assert_eq!(asked, 1);
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert!(!a.exists());
    untouched(&to);
}

#[cfg(windows)]
#[test]
fn a_read_only_file_is_still_replaced_by_a_rename() {
    let top = tempfile::tempdir().unwrap();
    let (from, to) = (top.path().join("new"), top.path().join("old"));
    std::fs::write(&from, "new").unwrap();
    std::fs::write(&to, "old").unwrap();
    let mut read_only = std::fs::metadata(&to).unwrap().permissions();
    read_only.set_readonly(true);
    std::fs::set_permissions(&to, read_only).unwrap();
    let mut job = renaming(&from, &to);
    job.options.copy_options.conflict_policy = ConflictPolicy::Overwrite;
    let (asked, outcome) = run(job, || Answer::Skip);
    assert_eq!(asked, 0);
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert!(!from.exists());
    assert_eq!(std::fs::read(&to).unwrap(), b"new");
}

/// Also what a job writes under a temporary name first and then renames over
/// the target.
#[cfg(windows)]
#[test]
fn a_read_only_file_is_still_replaced_by_what_a_job_wrote() {
    let top = tempfile::tempdir().unwrap();
    let input = top.path().join("data.bin.b64");
    std::fs::write(&input, "bmV3\n").unwrap();
    let to = top.path().join("data.bin");
    std::fs::write(&to, "old").unwrap();
    let mut read_only = std::fs::metadata(&to).unwrap().permissions();
    read_only.set_readonly(true);
    std::fs::set_permissions(&to, read_only).unwrap();
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(crate::coding::DecodeFiles::new(
        vec![Location::local(&input)],
        Location::local(top.path()),
    ));
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            JobEvent::Question { reply, .. } => reply.send(Answer::Overwrite).unwrap(),
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => break outcome,
            _ => {}
        }
    };
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(std::fs::read(&to).unwrap(), b"new");
}

/// Moves `from` onto the existing `to` with "Overwrite" set beforehand.
fn overwriting(from: &Path, to: &Path) -> (usize, Outcome) {
    let mut job = renaming(from, to);
    job.options.copy_options.conflict_policy = ConflictPolicy::Overwrite;
    run(job, || Answer::Skip)
}

#[test]
fn a_folder_onto_an_empty_folder_is_merged_without_a_question() {
    let (top, a) = tree();
    let to = top.path().join("b");
    std::fs::create_dir(&to).unwrap();
    let (asked, outcome) = overwriting(&a, &to);
    assert_eq!(asked, 0);
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert!(!a.exists());
    untouched(&to);
}

#[test]
fn a_folder_moved_into_a_folder_that_has_it_is_merged() {
    let (top, a) = tree();
    let into = top.path().join("into");
    std::fs::create_dir_all(into.join("a")).unwrap();
    std::fs::write(into.join("a").join("three"), "3").unwrap();
    let mut job = Move::new(vec![Location::local(&a)], Location::local(&into));
    job.options.copy_options.conflict_policy = ConflictPolicy::Overwrite;
    let (asked, outcome) = run(job, || Answer::Skip);
    assert_eq!(asked, 0);
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert!(!a.exists());
    untouched(&into.join("a"));
    assert_eq!(std::fs::read(into.join("a").join("three")).unwrap(), b"3");
}

/// What a merge copied but cannot remove stays, and is named.
#[cfg(unix)]
#[test]
fn a_merge_names_what_it_could_not_remove() {
    use std::os::unix::fs::PermissionsExt as _;

    let (top, a) = tree();
    let to = top.path().join("b");
    std::fs::create_dir(&to).unwrap();
    let sub = a.join("sub");
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (_, outcome) = overwriting(&a, &to);
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let named: Vec<_> = errors.iter().map(|error| error.location.clone()).collect();
    assert_eq!(named, [Location::local(sub.join("two"))]);
    assert!(sub.join("two").exists() && !a.join("one").exists());
    assert_eq!(std::fs::read(to.join("sub").join("two")).unwrap(), b"2");
}

/// The same on Windows, with a file another program has open.
#[cfg(windows)]
#[test]
fn a_merge_names_the_file_in_use_it_had_to_leave() {
    use std::os::windows::fs::OpenOptionsExt as _;

    const SHARE_READ: u32 = 1;
    let (top, a) = tree();
    let to = top.path().join("b");
    std::fs::create_dir(&to).unwrap();
    let held = a.join("sub").join("two");
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(&held)
        .unwrap();
    let (_, outcome) = overwriting(&a, &to);
    drop(open);
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let named: Vec<_> = errors.iter().map(|error| error.location.clone()).collect();
    assert_eq!(named, [Location::local(&held)]);
    assert!(held.exists() && !a.join("one").exists());
    untouched(&to);
}

/// A move of what a mask takes renames each file, and copies none that it may
/// not take out of its folder.
#[cfg(unix)]
#[test]
fn a_masked_move_without_the_right_copies_nothing() {
    use std::os::unix::fs::PermissionsExt as _;

    let (top, a) = tree();
    let into = top.path().join("into");
    std::fs::create_dir(&into).unwrap();
    std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (asked, outcome) = run(masked(&a.join("one"), &into), || Answer::Skip);
    std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(asked, 1);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert!(!into.join("one").exists());
    untouched(&a);
}

#[cfg(windows)]
#[test]
fn a_masked_move_of_a_file_in_use_copies_nothing() {
    use std::os::windows::fs::OpenOptionsExt as _;

    const SHARE_READ: u32 = 1;
    let (top, a) = tree();
    let into = top.path().join("into");
    std::fs::create_dir(&into).unwrap();
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(a.join("one"))
        .unwrap();
    let (asked, outcome) = run(masked(&a.join("one"), &into), || Answer::Skip);
    drop(open);
    assert_eq!(asked, 1);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert!(!into.join("one").exists());
    untouched(&a);
}

/// A move of `file` with a mask that takes it.
fn masked(file: &Path, into: &Path) -> Move {
    let mut job = Move::new(vec![Location::local(file)], Location::local(into));
    job.options.copy_options.mask = Some(crate::Mask::parse("*").expect("mask"));
    job
}
